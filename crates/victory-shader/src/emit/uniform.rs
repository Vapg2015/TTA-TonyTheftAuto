//! Console-wave uniformity and per-lane branch region analyses for `emit::lower`.
//!
//! Two distinct uniformity notions are tracked:
//! - **Thread-group all-lane blocks ([`all_lane_blocks`]):** blocks every lane of the thread
//!   group reaches together (ignoring only `Atom::Uniform` and wave-wide branches). Used to gate
//!   group barriers (`exchange_halves`, `split_lds`) and to select branches for `structure_wide`.
//! - **Console-wave uniformity ([`lane_uniform`]):** VGPR values guaranteed to hold the exact same
//!   32-bit value across all lanes of a single console wave (both 32-lane host halves of a 64-lane
//!   console wave), even when distinct console waves within the same thread group take different
//!   paths (such as the BVH builder's per-wave LDS prefix-scan loops). Used at
//!   `v_readfirstlane_b32` so both halves take their own first lane with zero group barriers.

use std::collections::{HashMap, HashSet};

use crate::gfx10::{Fields, NULL, Operand};
use crate::io::{Input, Io};
use crate::ir::{Inst, Program, Reg, Value};
use crate::native::{NativeProgram, StageIo};
use crate::structure::{Atom, Bool, LaneExit, Structured};

/// Per IR block: every lane of the wave that started the program runs it – no per-lane branch
/// separates it from the entry (it lies in no lane branch's region: the blocks reachable from
/// the branch that do not post-dominate it). None with an indirect exit (not followed).
pub(super) fn all_lane_blocks(st: &Structured) -> Option<Vec<bool>> {
    let n = st.exits.len();
    let mut all = vec![true; n];
    for (_, region) in lane_regions(st)? {
        for b in (0..n).filter(|&b| region[b]) {
            all[b] = false;
        }
    }
    Some(all)
}

/// Every per-lane branch (by its block) with its region: the blocks reachable from it that do
/// not post-dominate it, which only some lanes run. Not the branches the wave takes together
/// ([`Structured::wide`]), nor those on scalar conditions. None with an indirect exit.
fn lane_regions(st: &Structured) -> Option<Vec<(usize, Vec<bool>)>> {
    branch_regions(st, |d, when| {
        st.wide.contains(&d)
            || st
                .bools
                .support(when)
                .iter()
                .all(|a| matches!(a, Atom::Uniform(_)))
    })
}

/// Every branch not satisfied by `uniform_branch`, with its region: the blocks reachable from it
/// that do not post-dominate it. None with an indirect exit.
fn branch_regions(
    st: &Structured,
    uniform_branch: impl Fn(usize, Bool) -> bool,
) -> Option<Vec<(usize, Vec<bool>)>> {
    let n = st.exits.len();
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (b, e) in st.exits.iter().enumerate() {
        match *e {
            LaneExit::Jump(t) => succ[b].push(t),
            LaneExit::Branch { taken, not_taken, .. } => {
                succ[b].push(taken);
                succ[b].push(not_taken);
            }
            LaneExit::End => {}
            LaneExit::Indirect => return None,
        }
    }
    // post-dominators (bitsets; a virtual exit after every End)
    let words = n.div_ceil(64);
    let full = vec![u64::MAX; words];
    let mut pdom: Vec<Vec<u64>> = (0..n)
        .map(|b| {
            if succ[b].is_empty() {
                let mut v = vec![0; words];
                v[b / 64] |= 1 << (b % 64);
                v
            } else {
                full.clone()
            }
        })
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..n).rev() {
            if succ[b].is_empty() {
                continue;
            }
            let mut v = full.clone();
            for &t in &succ[b] {
                for w in 0..words {
                    v[w] &= pdom[t][w];
                }
            }
            v[b / 64] |= 1 << (b % 64);
            if v != pdom[b] {
                pdom[b] = v;
                changed = true;
            }
        }
    }
    let mut regions = Vec::new();
    for (d, e) in st.exits.iter().enumerate() {
        let LaneExit::Branch { when, .. } = *e else { continue };
        if uniform_branch(d, when) {
            continue;
        }
        // blocks reachable from the branch that do not post-dominate it
        let mut seen = vec![false; n];
        let mut stack: Vec<usize> = succ[d].clone();
        while let Some(b) = stack.pop() {
            if seen[b] || pdom[d][b / 64] >> (b % 64) & 1 == 1 {
                continue;
            }
            seen[b] = true;
            stack.extend(succ[b].iter().copied());
        }
        regions.push((d, seen));
    }
    Some(regions)
}

/// The per-lane branches (by block) whose regions hold a block of `needs` (blocks where two
/// host waves must meet, [`super::lower::take_needs`]): the ones to take wave-wide
/// ([`crate::structure::structure_wide`]) so that every lane runs those blocks. None if one
/// of them is a branch whose wave-wide meaning is not known ([`Structured::wave_any`]).
pub(super) fn branches_around(st: &Structured, needs: &[usize]) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for (d, region) in lane_regions(st)? {
        if needs.iter().any(|&b| region.get(b).copied().unwrap_or(false)) {
            st.wave_any.get(d).copied().flatten()?;
            out.push(d);
        }
    }
    Some(out)
}

/// VGPR values that hold the exact same 32-bit value in every lane of a console wave
/// (`all` is [`all_lane_blocks`]): written from scalars, constants, console-wave-uniform thread
/// coordinates (`ThreadIdInGroup(0) >> log2(wave)` when the X dimension is a multiple of the
/// console wave size), uniform LDS loads (`ds_read*` at a uniform address), and wave-uniform
/// control flow / loop-carried joins proven by greatest fixed point.
pub(super) fn lane_uniform(
    p: &Program,
    st: &Structured,
    io: &Io,
    native: &NativeProgram,
    all: &[bool],
) -> HashSet<Value> {
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let rpo = crate::ir::reverse_postorder(&p.blocks);
    let n_blocks = st.exits.len();

    // Console-wave-uniform compute inputs: `thread_id` maps console thread index
    // `f = wave * console_wave + console_lane` into `(f % X, (f / X) % Y, f / (X * Y))`.
    // When `wave | X` (or the whole group fits in one wave), `tid.x >> k` for `k >= log2(wave)`,
    // `tid.y`, and `tid.z` are identical across every lane of a console wave.
    let mut seed_v: HashSet<Value> = HashSet::new();
    let mut tid_x_vals: HashSet<Value> = HashSet::new();
    let (wave_shift, tid_x_aligned) = match native.io {
        StageIo::Cs(cs) => {
            let wave = if native.wave64 { 64u32 } else { 32u32 };
            let total = cs.threads.iter().product::<u32>();
            let x_aligned = cs.threads[0].is_multiple_of(wave) || total <= wave;
            let xy_aligned = (cs.threads[0] * cs.threads[1]).is_multiple_of(wave) || total <= wave;
            for &(v, inp) in &io.inputs {
                match inp {
                    Input::ThreadIdInGroup(0) => {
                        tid_x_vals.insert(v);
                    }
                    Input::ThreadIdInGroup(1) if x_aligned || cs.threads[1] == 1 => {
                        seed_v.insert(v);
                    }
                    Input::ThreadIdInGroup(2) if xy_aligned || cs.threads[2] == 1 => {
                        seed_v.insert(v);
                    }
                    Input::GroupId(_) | Input::GroupInfo | Input::MeshGroup => {
                        seed_v.insert(v);
                    }
                    _ => {}
                }
            }
            (wave.trailing_zeros(), x_aligned)
        }
        _ => (6, false),
    };

    let const_u32 = |op: &Operand| match *op {
        Operand::Const(c) => crate::resource::inline(c),
        Operand::Literal(x) => Some(x),
        _ => None,
    };
    let is_wave_index = |inst: &Inst| -> bool {
        if !tid_x_aligned {
            return false;
        }
        let Fields::Valu(v) = &inst.fields else {
            return false;
        };
        if v.dpp.is_some() || v.sdwa.is_some() || v.abs != 0 || v.neg != 0 || v.clamp || v.omod != 0
        {
            return false;
        }
        let reads_tid_x = |op: &Operand| match *op {
            Operand::Vector { reg, dwords: 1 } => {
                inst.read(Reg::V(reg)).is_some_and(|x| tid_x_vals.contains(&x))
            }
            _ => false,
        };
        match (inst.name(), &v.src[..]) {
            ("v_lshrrev_b32", [k, tid]) | ("v_lshr_b32", [tid, k]) => {
                const_u32(k).is_some_and(|s| s >= wave_shift) && reads_tid_x(tid)
            }
            _ => false,
        }
    };

    // Scalars (and SCCs) whose uniformity depends on a `v_readfirstlane` / `v_readlane` in a block
    // where not every lane of the group runs (`!all[b]`). Tracking them in the same fixed point
    // prevents a circular self-proof where a non-uniform VGPR passes through `v_readfirstlane`
    // into an SGPR and back into the VGPR.
    let mut suspect_s: HashSet<Value> = HashSet::new();
    for &b in &rpo {
        if all.get(b).copied().unwrap_or(false) {
            continue;
        }
        for inst in &p.blocks[b].insts {
            if matches!(inst.name(), "v_readfirstlane_b32" | "v_readlane_b32") {
                for &(r, w) in &inst.writes {
                    if matches!(r, Reg::S(_)) && !is_mask(w) {
                        suspect_s.insert(w);
                    }
                }
            }
        }
    }
    if !suspect_s.is_empty() {
        let mut grew = true;
        while grew {
            grew = false;
            for &b in &rpo {
                let block = &p.blocks[b];
                for phi in &block.phis {
                    if matches!(phi.reg, Reg::S(_) | Reg::Scc)
                        && !is_mask(phi.value)
                        && phi.args.iter().any(|a| suspect_s.contains(a))
                    {
                        grew |= suspect_s.insert(phi.value);
                    }
                }
                for inst in &block.insts {
                    if matches!(inst.fields, Fields::Sop { .. } | Fields::Smem { .. })
                        && inst.reads.iter().any(|r| suspect_s.contains(&r.1))
                    {
                        for &(r, w) in &inst.writes {
                            if matches!(r, Reg::S(_) | Reg::Scc) && !is_mask(w) {
                                grew |= suspect_s.insert(w);
                            }
                        }
                    }
                }
            }
        }
    }

    // Map each `Atom::Phi(id)` mask phi to its IR block.
    let mut mphi_block: HashMap<Value, usize> = HashMap::new();
    for &b in &rpo {
        for phi in &p.blocks[b].phis {
            if st.phi_masks.contains_key(&phi.value) {
                mphi_block.insert(phi.value, b);
            }
        }
    }

    // Optimistic greatest fixed point: start with all candidate values/compares/mask-phis assumed
    // wave-uniform and shrink monotonically until every surviving element is justified solely by
    // surviving elements and wave-uniform control flow.
    let mut uniform_v: HashSet<Value> = seed_v.clone();
    let mut uniform_s: HashSet<Value> = suspect_s.clone();
    let mut uniform_cmp: HashSet<Value> = HashSet::new();
    let mut uniform_mphi: HashSet<Value> = mphi_block.keys().copied().collect();
    for &b in &rpo {
        let block = &p.blocks[b];
        for phi in &block.phis {
            if matches!(phi.reg, Reg::V(_)) {
                uniform_v.insert(phi.value);
            }
        }
        for inst in &block.insts {
            let name = inst.name();
            match &inst.fields {
                Fields::Valu(v) if v.dpp.is_none() && v.sdwa.is_none() => {
                    if name.starts_with("v_cmp") {
                        for &(r, w) in &inst.writes {
                            if matches!(r, Reg::S(_)) && !st.highs.contains_key(&w) {
                                uniform_cmp.insert(w);
                            }
                        }
                    } else if !name.starts_with("v_mbcnt") && !name.contains("lane") {
                        for &(r, w) in &inst.writes {
                            if matches!(r, Reg::V(_)) {
                                uniform_v.insert(w);
                            } else if matches!(r, Reg::S(_))
                                && st.masks.contains_key(&w)
                                && !st.highs.contains_key(&w)
                            {
                                uniform_cmp.insert(w);
                            }
                        }
                    }
                }
                Fields::Ds {
                    addr: Some(_),
                    gds: false,
                    ..
                } if name.starts_with("ds_read") => {
                    for &(r, w) in &inst.writes {
                        if matches!(r, Reg::V(_)) {
                            uniform_v.insert(w);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    loop {
        let bool_uniform = |bool_id: Bool,
                            cmps: &HashSet<Value>,
                            mphis: &HashSet<Value>,
                            uni_s: &HashSet<Value>| {
            st.bools.support(bool_id).iter().all(|a| match *a {
                Atom::Uniform(scc) => !suspect_s.contains(&scc) || uni_s.contains(&scc),
                Atom::Lane(v) => cmps.contains(&v),
                Atom::Phi(v) => mphis.contains(&v),
                Atom::Quad(_) | Atom::Opaque(..) | Atom::Constant(_) => false,
            })
        };

        // Blocks where all lanes of a single console wave arrive together (even if different
        // console waves in the group take different paths).
        let wave_all: Vec<bool> = match branch_regions(st, |d, when| {
            st.wide.contains(&d) || bool_uniform(when, &uniform_cmp, &uniform_mphi, &uniform_s)
        }) {
            Some(regions) => {
                let mut w = vec![true; n_blocks];
                for (_, region) in regions {
                    for b in (0..n_blocks).filter(|&b| region[b]) {
                        w[b] = false;
                    }
                }
                w
            }
            None => all.to_vec(),
        };

        let mut next_mphi: HashSet<Value> = HashSet::new();
        for (&id, &b) in &mphi_block {
            if !uniform_mphi.contains(&id) {
                continue;
            }
            let preds = &p.blocks[b].preds;
            let whole =
                !preds.is_empty() && preds.iter().all(|&q| wave_all.get(q).copied().unwrap_or(false));
            if whole
                && st.phi_masks.get(&id).is_some_and(|ms| {
                    ms.iter()
                        .all(|&m| bool_uniform(m, &uniform_cmp, &uniform_mphi, &uniform_s))
                })
            {
                next_mphi.insert(id);
            }
        }

        let mut next_v: HashSet<Value> = seed_v.clone();
        let mut next_s: HashSet<Value> = HashSet::new();
        let mut next_cmp: HashSet<Value> = HashSet::new();

        let mask_uniform = |x: Value| -> bool {
            let lo = st.highs.get(&x).copied().unwrap_or(x);
            st.masks
                .get(&lo)
                .is_some_and(|&m| bool_uniform(m, &uniform_cmp, &uniform_mphi, &uniform_s))
        };
        let op_uniform = |inst: &Inst, op: &Operand| -> bool {
            match *op {
                Operand::Vector { reg, dwords } => {
                    let end = reg.saturating_add(dwords);
                    let mut any = false;
                    for &(r, x) in &inst.reads {
                        if let Reg::V(rx) = r
                            && rx >= reg
                            && rx < end
                        {
                            any = true;
                            if !uniform_v.contains(&x) {
                                return false;
                            }
                        }
                    }
                    any
                }
                Operand::Scalar { code, dwords } if code != NULL => {
                    let end = code.saturating_add(dwords);
                    for &(r, x) in &inst.reads {
                        if let Reg::S(rs) = r
                            && rs >= code
                            && rs < end
                        {
                            if is_mask(x) {
                                if !mask_uniform(x) {
                                    return false;
                                }
                            } else if suspect_s.contains(&x) && !uniform_s.contains(&x) {
                                return false;
                            }
                        }
                    }
                    true
                }
                _ => true,
            }
        };

        for &b in &rpo {
            let block = &p.blocks[b];
            let whole = !block.preds.is_empty()
                && block
                    .preds
                    .iter()
                    .all(|&q| wave_all.get(q).copied().unwrap_or(false));
            for phi in &block.phis {
                if matches!(phi.reg, Reg::V(_))
                    && uniform_v.contains(&phi.value)
                    && whole
                    && phi.args.iter().all(|a| uniform_v.contains(a))
                {
                    next_v.insert(phi.value);
                } else if suspect_s.contains(&phi.value)
                    && uniform_s.contains(&phi.value)
                    && whole
                    && phi
                        .args
                        .iter()
                        .all(|a| !suspect_s.contains(a) || uniform_s.contains(a))
                {
                    next_s.insert(phi.value);
                }
            }
            for (i, inst) in block.insts.iter().enumerate() {
                let name = inst.name();
                let guard = st.guards[b][i];
                let guard_ok = guard
                    .is_none_or(|g| bool_uniform(g, &uniform_cmp, &uniform_mphi, &uniform_s));
                let old_ok = guard.is_none()
                    || inst.writes.iter().all(|&(r, _)| match r {
                        Reg::V(_) => inst.read(r).is_none_or(|old| uniform_v.contains(&old)),
                        _ => true,
                    });
                match &inst.fields {
                    Fields::Valu(v) if v.dpp.is_none() && v.sdwa.is_none() => {
                        if name == "v_readfirstlane_b32" {
                            if v.src.first().is_some_and(|op| op_uniform(inst, op)) {
                                for &(r, w) in &inst.writes {
                                    if matches!(r, Reg::S(_)) && suspect_s.contains(&w) {
                                        next_s.insert(w);
                                    }
                                }
                            }
                        } else if name.starts_with("v_cmp") {
                            if v.src.iter().all(|op| op_uniform(inst, op)) {
                                for &(r, w) in &inst.writes {
                                    if matches!(r, Reg::S(_))
                                        && !st.highs.contains_key(&w)
                                        && uniform_cmp.contains(&w)
                                    {
                                        next_cmp.insert(w);
                                    }
                                }
                            }
                        } else if !name.starts_with("v_mbcnt")
                            && !name.contains("lane")
                            && guard_ok
                            && old_ok
                            && (is_wave_index(inst)
                                || v.src.iter().all(|op| op_uniform(inst, op)))
                        {
                            for &(r, w) in &inst.writes {
                                if matches!(r, Reg::V(_)) && uniform_v.contains(&w) {
                                    next_v.insert(w);
                                } else if matches!(r, Reg::S(_))
                                    && st.masks.contains_key(&w)
                                    && !st.highs.contains_key(&w)
                                    && uniform_cmp.contains(&w)
                                {
                                    next_cmp.insert(w);
                                }
                            }
                        }
                    }
                    Fields::Ds {
                        addr: Some(addr),
                        gds: false,
                        ..
                    } if name.starts_with("ds_read") => {
                        if guard_ok && old_ok && op_uniform(inst, addr) {
                            for &(r, w) in &inst.writes {
                                if matches!(r, Reg::V(_)) && uniform_v.contains(&w) {
                                    next_v.insert(w);
                                }
                            }
                        }
                    }
                    Fields::Sop { .. } | Fields::Smem { .. } => {
                        if inst.writes.iter().any(|w| suspect_s.contains(&w.1)) {
                            let reads_ok = inst.reads.iter().all(|&(_, x)| {
                                if is_mask(x) {
                                    mask_uniform(x)
                                } else if suspect_s.contains(&x) {
                                    uniform_s.contains(&x)
                                } else {
                                    true
                                }
                            });
                            if reads_ok {
                                for &(_, w) in &inst.writes {
                                    if suspect_s.contains(&w) && uniform_s.contains(&w) {
                                        next_s.insert(w);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        if next_v == uniform_v
            && next_s == uniform_s
            && next_cmp == uniform_cmp
            && next_mphi == uniform_mphi
        {
            break;
        }
        uniform_v = next_v;
        uniform_s = next_s;
        uniform_cmp = next_cmp;
        uniform_mphi = next_mphi;
    }

    uniform_v
}
