#![cfg(windows)]

use victory_core::sdk::{
    SdkComponent, SdkError, default_streamline_manifest, fetch_https_verified, sha256_bytes,
    verify_sdk_dir,
};
use victory_core::{PolicyError, UpscalerPreference};
use victory_gpu::streamline::abi;
use victory_gpu::streamline::plan::Mode;
use victory_gpu::streamline::{
    COLOUR, DEPTH, GBuffer, MOTION, OUTPUT, RR_HYSTERESIS_FRAMES, SwapColorSpace,
    UpscalerController, UpscalerState, ada_suite_status, color_space_for_raw_format,
};
use victory_hle::modules::fidelityfx::{
    FFX_API_DISPATCH_DESC_TYPE_UPSCALE, FFX_API_DISPATCH_DESC_TYPE_UPSCALE_GBUFFER,
    FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_RENDER_RESOLUTION_FROM_QUALITY_MODE, FFX_API_RETURN_OK,
    FFX_UPSCALE_QUALITY_MODE_QUALITY, FfxApiCreateContextDescUpscale, FfxApiDimensions2D,
    FfxApiDispatchDescUpscale, FfxApiDispatchDescUpscaleGBuffer, FfxApiFloatCoords2D, FfxApiHeader,
    FfxApiHeaderMut, FfxApiQueryDescUpscaleGetRenderResolutionFromQualityMode, FfxApiResource,
    build_upscale_payload, dispatch_count, ffxCreateContext, ffxDestroyContext, ffxDispatch,
    ffxQuery, render_resolution_for_dlss_mode,
};
use victory_hle::registry;

#[test]
fn fidelityfx_imports_resolve_to_hle() {
    let module = registry()
        .iter()
        .find(|m| m.serves("amd_fidelityfx_loader_xbox.dll"))
        .expect("fidelityfx HLE module must be registered");
    for export in [
        "ffxCreateContext",
        "ffxDestroyContext",
        "ffxDispatch",
        "ffxQuery",
    ] {
        assert!(
            module.exports.iter().any(|e| e.name == export && e.address != 0),
            "expected HLE export for {export}"
        );
    }
}

#[test]
fn dlss_quality_render_scale_1440p_is_1706x960() {
    assert_eq!(
        render_resolution_for_dlss_mode(2560, 1440, Mode::Quality),
        [1706, 960]
    );
    assert_eq!(
        render_resolution_for_dlss_mode(2560, 1440, Mode::Dlaa),
        [2560, 1440]
    );
    assert_eq!(
        render_resolution_for_dlss_mode(2560, 1440, Mode::Performance),
        [1280, 720]
    );

    let mut rw = 0u32;
    let mut rh = 0u32;
    let mut q = FfxApiQueryDescUpscaleGetRenderResolutionFromQualityMode {
        header: FfxApiHeaderMut {
            r#type: FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_RENDER_RESOLUTION_FROM_QUALITY_MODE,
            p_next: std::ptr::null_mut(),
        },
        display_width: 2560,
        display_height: 1440,
        quality_mode: FFX_UPSCALE_QUALITY_MODE_QUALITY,
        p_out_render_width: &mut rw,
        p_out_render_height: &mut rh,
    };
    assert_eq!(
        unsafe { ffxQuery(std::ptr::null_mut(), &mut q.header) },
        FFX_API_RETURN_OK
    );
    assert_eq!([rw, rh], [1706, 960]);
}

#[test]
fn synthetic_ffx_dispatch_with_gbuffer_chain_builds_and_handles_missing_sl() {
    let create_desc = FfxApiCreateContextDescUpscale {
        header: FfxApiHeader {
            r#type: 0x0001_0000,
            p_next: std::ptr::null(),
        },
        flags: 0,
        max_render_size: FfxApiDimensions2D {
            width: 1706,
            height: 960,
        },
        max_upscale_size: FfxApiDimensions2D {
            width: 2560,
            height: 1440,
        },
    };
    let mut ctx: usize = 0;
    assert_eq!(
        unsafe { ffxCreateContext(&mut ctx, &create_desc.header, std::ptr::null()) },
        FFX_API_RETURN_OK
    );
    assert_ne!(ctx, 0);

    let dummy_res = |tag: usize| FfxApiResource {
        resource: tag as *const _,
        state: 0x80,
    };

    let gb_desc = FfxApiDispatchDescUpscaleGBuffer {
        header: FfxApiHeader {
            r#type: FFX_API_DISPATCH_DESC_TYPE_UPSCALE_GBUFFER,
            p_next: std::ptr::null(),
        },
        diffuse_albedo: dummy_res(0x1001),
        specular_albedo: dummy_res(0x1002),
        normal_roughness: dummy_res(0x1003),
        specular_hit_distance: dummy_res(0x1004),
    };

    let up_desc = FfxApiDispatchDescUpscale {
        header: FfxApiHeader {
            r#type: FFX_API_DISPATCH_DESC_TYPE_UPSCALE,
            p_next: &gb_desc.header,
        },
        command_list: 0x2000 as *const _,
        color: dummy_res(0x1010),
        depth: dummy_res(0x1011),
        motion_vectors: dummy_res(0x1012),
        exposure: FfxApiResource::default(),
        reactive: FfxApiResource::default(),
        transparency_and_composition: FfxApiResource::default(),
        output: dummy_res(0x1013),
        jitter_offset: FfxApiFloatCoords2D { x: 0.25, y: -0.25 },
        motion_vector_scale: FfxApiFloatCoords2D { x: 1.0, y: 1.0 },
        render_size: FfxApiDimensions2D {
            width: 1706,
            height: 960,
        },
        upscale_size: FfxApiDimensions2D {
            width: 2560,
            height: 1440,
        },
        frame_time_delta: 16.6,
        pre_exposure: 1.0,
        camera_near: 1000.0,
        camera_far: 0.1,
        camera_fov_angle_vertical: 1.0,
        view_space_to_meters_factor: 1.0,
        flags: 0,
        reset: false,
    };

    let payload = build_upscale_payload(ctx, &up_desc, Some(&gb_desc));
    assert!(!payload.resources[COLOUR].0.is_null());
    assert!(!payload.resources[DEPTH].0.is_null());
    assert!(!payload.resources[MOTION].0.is_null());
    assert!(!payload.resources[OUTPUT].0.is_null());
    assert!(payload.gbuffer.has_complete_rr());
    assert!(payload.camera.depth_inverted());

    let before = dispatch_count();
    assert_eq!(
        unsafe { ffxDispatch(&mut ctx, &up_desc.header) },
        FFX_API_RETURN_OK
    );
    assert!(dispatch_count() > before);

    assert_eq!(
        unsafe { ffxDestroyContext(&mut ctx, std::ptr::null()) },
        FFX_API_RETURN_OK
    );
    assert_eq!(ctx, 0);
}

#[test]
fn cyclic_pnext_chain_is_bounded() {
    let mut cyclic = FfxApiHeader {
        r#type: 0xDEAD_BEEF,
        p_next: std::ptr::null(),
    };
    cyclic.p_next = &cyclic;
    let mut ctx: usize = 1;
    assert_eq!(unsafe { ffxDispatch(&mut ctx, &cyclic) }, FFX_API_RETURN_OK);
}

#[test]
fn gbuffer_abi_tags_and_defaults_are_valid() {
    let gb = GBuffer::default();
    assert!(!gb.any());
    assert!(!gb.has_complete_rr());
    assert_ne!(abi::BUFFER_DIFFUSE_ALBEDO, 0);
    assert_ne!(abi::BUFFER_SPECULAR_ALBEDO, 0);
    assert_ne!(abi::BUFFER_NORMAL_ROUGHNESS, 0);
    assert_ne!(abi::BUFFER_SPECULAR_HIT_DISTANCE, 0);
}

#[test]
fn streamline_ada_abi_layouts_match_c_repr() {
    assert_eq!(std::mem::size_of::<abi::BaseStructure>(), 8);
    assert_eq!(std::mem::offset_of!(abi::DlssOptions, base), 0);
    assert_eq!(std::mem::offset_of!(abi::DlssOptions, mode), 8);
    assert_eq!(std::mem::offset_of!(abi::DlssDOptions, base), 0);
    assert_eq!(std::mem::offset_of!(abi::DlssDOptions, mode), 8);
    assert_eq!(std::mem::offset_of!(abi::DlssDOptions, normal_roughness_mode), 24);
    assert_eq!(std::mem::offset_of!(abi::NisOptions, base), 0);
    assert_eq!(std::mem::offset_of!(abi::DeepDvcOptions, base), 0);
    assert_eq!(std::mem::offset_of!(abi::NrdOptions, base), 0);
    assert_eq!(std::mem::offset_of!(abi::ReflexOptions, base), 0);
    assert!(std::mem::size_of::<abi::ResourceTag>() >= 32);
}

#[test]
fn sdk_verifier_rejects_untrusted_and_inside_game_dir() {
    let temp = tempfile::tempdir().expect("tempdir");
    let game_dir = temp.path().join("game");
    let sdk_dir = temp.path().join("sdk");
    std::fs::create_dir_all(&game_dir).expect("mkdir game");
    std::fs::create_dir_all(&sdk_dir).expect("mkdir sdk");

    let inside_game = game_dir.join("sdk");
    let manifest = default_streamline_manifest();
    assert!(matches!(
        verify_sdk_dir(&inside_game, &manifest, Some(&game_dir)),
        Err(SdkError::Policy(PolicyError::InsideGameDir { .. }))
    ));

    let fake_dll = sdk_dir.join("sl.interposer.dll");
    std::fs::write(&fake_dll, b"MZ-unsigned").expect("write");

    let mut comp = SdkComponent::new("sl.interposer.dll");
    comp.required = true;
    comp.expected_sha256 = Some(sha256_bytes(b"MZ-unsigned"));
    comp.require_authenticode = true;
    assert!(matches!(
        verify_sdk_dir(&sdk_dir, &[comp], Some(&game_dir)),
        Err(SdkError::UntrustedSignature { .. })
    ));

    assert!(matches!(
        fetch_https_verified(
            "http://insecure.example/sl.interposer.dll",
            &sdk_dir,
            "sl.interposer.dll",
            Some(&game_dir),
            None,
            true,
        ),
        Err(SdkError::InsecureUrl(_))
    ));
}

#[test]
fn upscaler_state_machine_fallback_hysteresis_and_eviction() {
    let mut ctrl = UpscalerController::new(UpscalerPreference::RayReconstructionAuto, true, true);
    assert_eq!(ctrl.step(true).active_feature, Some(abi::FEATURE_DLSS_RR));
    assert_eq!(ctrl.state, UpscalerState::ActiveRayReconstruction);

    // Dropping G-Buffer triggers eviction of RR weights and 120-frame hysteresis lock.
    let drop_decision = ctrl.step(false);
    assert_eq!(drop_decision.active_feature, Some(abi::FEATURE_DLSS));
    assert_eq!(drop_decision.evict_feature, Some(abi::FEATURE_DLSS_RR));
    assert_eq!(ctrl.evicted_rr_count, 1);

    for _ in 0..RR_HYSTERESIS_FRAMES {
        let hold = ctrl.step(true);
        assert_eq!(hold.active_feature, Some(abi::FEATURE_DLSS));
        assert_eq!(hold.evict_feature, None);
    }

    let recover = ctrl.step(true);
    assert_eq!(recover.active_feature, Some(abi::FEATURE_DLSS_RR));
    assert_eq!(recover.evict_feature, Some(abi::FEATURE_DLSS));
    assert_eq!(ctrl.evicted_sr_count, 1);

    let _status = ada_suite_status();
}

#[test]
fn swapchain_hdr10_and_scrgb_color_space_mapping() {
    assert_eq!(color_space_for_raw_format(24), SwapColorSpace::Hdr10);
    assert_eq!(color_space_for_raw_format(10), SwapColorSpace::ScRgb);
    assert_eq!(color_space_for_raw_format(28), SwapColorSpace::Sdr);
}
