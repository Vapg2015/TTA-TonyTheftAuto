//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

#[cfg(windows)]
mod backreads;
#[cfg(all(windows, feature = "diagnostics"))]
mod capture;
#[cfg(windows)]
mod cardmeter;
#[cfg(all(windows, feature = "diagnostics"))]
mod renderdoc;
#[cfg(all(windows, feature = "diagnostics"))]
mod shot;
pub mod console;
#[cfg(all(windows, feature = "diagnostics"))]
mod copystat;
pub mod descriptor;
pub mod device;
#[cfg(windows)]
mod drvwatch;
#[cfg(windows)]
mod fpsbox;
#[cfg(windows)]
mod spread;
#[cfg(windows)]
mod draw;
pub mod dxgi;
pub mod fence;
pub mod frame;
#[cfg(windows)]
pub mod framelog;
#[cfg(windows)]
mod host;
#[cfg(windows)]
pub mod streamline;
#[cfg(windows)]
mod save_share;
#[cfg(windows)]
mod external;
#[cfg(windows)]
mod indirect;
#[cfg(windows)]
mod inplace;
pub mod list;
pub mod object;
pub mod pipeline;
#[cfg(windows)]
mod plaincopy;
#[cfg(windows)]
mod primitive;
#[cfg(all(windows, feature = "diagnostics"))]
mod profile;
pub mod query;
pub mod queue;
#[cfg(windows)]
mod queue2;
pub mod resource;
pub mod root;
#[cfg(windows)]
mod sampler;
#[cfg(windows)]
pub mod shader_cache;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
mod shadow;
#[cfg(windows)]
mod tiles;
pub mod signature;
#[cfg(windows)]
mod texture;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod texback;

#[cfg(windows)]
pub use backreads::{
    BackObservation, BackPolicy, DEFAULT_WC_NO_BACK_MIN_KB, PageTransition, SelectiveDecision,
    SelectivePageMap, should_skip_wc_copy_back, wc_no_back_enabled, wc_no_back_min_bytes,
};
pub use descriptor::host::{is_sync_in_place_value, sync_in_place};
pub use device::unknown_pipeline_calls;
pub use queue::behind::{ThinLaneStats, ThinSubmitLane, thin_enabled};
#[cfg(windows)]
pub use draw::{MAX_GATHER_CUTS, should_cut_for_gather, texture_stage_budget};
#[cfg(windows)]
pub use host::{
    can_bury, card_hash_dispatch_groups, on_failure, partition_quarantine_batches, vram_idle_ms,
    SETTINGS_MENU_OPEN, MNK_BINDINGS_CHANGED,
};
#[cfg(windows)]
pub use indirect::compute_dispatch_x_chunks;
#[cfg(windows)]
pub use inplace::{
    is_soft_views_copies, soft_views_copies, title_memory_freeing, title_memory_section,
    title_memory_view,
};
#[cfg(windows)]
pub use memory::{
    AUTO_QUARANTINE_CLEAN_FRAMES, CopySlotPool, DEFAULT_COMMIT_FLOOR_MIB, DEFAULT_MAX_COPIES,
    DEFAULT_PREMAP_MIB, DEFAULT_RAW_WRITEBACK, MAX_COPIES_LIMIT, allocation_extent,
    allow_raw_memory_writeback, allow_tracked_mapping, has_commit_headroom, is_tracked_title,
    plan_premap_cells, should_bulk_refresh, should_premap_root_views,
    should_scan_speculative_constants, title_memory_alloc, title_memory_free, title_memory_reserve,
    title_memory_unreserve,
};
#[cfg(windows)]
pub use pipeline::code_stores_raw_memory;
#[cfg(windows)]
pub use texture::{is_texture_pool_value, texture_pool_enabled};
#[cfg(windows)]
pub use watch::{
    ABSENT_EVENT_ONLY, absent_note_valid, parse_absent_ms, title_memory_committed,
    title_memory_reading, title_memory_remapped, title_memory_remapping, title_memory_written,
    writing as kernel_will_write,
};
#[cfg(all(windows, feature = "diagnostics"))]
pub use host::panel::Panel;
#[cfg(windows)]
pub use host::menu::Menu;
#[cfg(windows)]
pub use streamline::{
    init as streamline_init, notice as streamline_notice, notice_at_start as streamline_notice_at_start,
    serving as streamline_serving, upscaling as streamline_upscaling,
    upscale as streamline_upscale, upscaler_destroyed as streamline_upscaler_destroyed,
    adapter_name as streamline_adapter_name, dlss_framegen_card as streamline_dlss_framegen_card,
    highest_shader_model as streamline_highest_shader_model,
    d3d12_core_path as streamline_d3d12_core_path, load_mod as streamline_load_mod,
    SHADER_MODEL_NEEDED as STREAMLINE_SHADER_MODEL_NEEDED,
    Available as StreamlineAvailable, Asked as StreamlineAsked, Upscale as StreamlineUpscale, Taken as StreamlineTaken,
    framegen_live as streamline_framegen_live, set_framegen as streamline_set_framegen,
    shown_per_frame as streamline_shown_per_frame,
};
// Internal functions (not re-exported): device_made, swap_chain_factory, swap_chain_made,
// present_hooked, present_begins, fresh_inputs, submitted, hudless_wanted,
// before_target_draw, hudless_submitted, hudless_for, Planes, Presenting
