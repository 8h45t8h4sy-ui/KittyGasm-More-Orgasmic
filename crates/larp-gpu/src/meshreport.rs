//! Host side of the mesh count experiment. Only report/verify shaders use
//! this UAV. Snapshot it on the graphics queue behind the mesh dispatches,
//! without racing the GPU or clearing counters while another group adds.
use std::sync::{Mutex, OnceLock};

use larp_shader::emit::{self, MESH_REPORT_BUCKETS, MESH_REPORT_DWORDS, mesh_report_cell as cell};
use windows::Win32::Graphics::Direct3D12::*;

use crate::host::host;
use crate::hostmem::Pool;

const WORDS: usize = (MESH_REPORT_BUCKETS * MESH_REPORT_DWORDS) as usize;
const BYTES: u64 = (WORDS * 4) as u64;
const USED: usize = cell::USED as usize;

struct Report {
    counters: ID3D12Resource,
    back: ID3D12Resource,
    _allocator: ID3D12CommandAllocator,
    copy: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    readings: Mutex<Readings>,
}

struct Readings {
    last: [u32; WORDS],
    total: [u64; USED],
    ticket: u64,
}

static REPORT: OnceLock<Option<Report>> = OnceLock::new();

fn make() -> Option<Report> {
    let h = host()?;
    // Committed, so the first snapshot starts at zero.
    let counters = h.uav_buffer(Pool::Diagnostics, BYTES)?;
    let back = h.read_back_buffer(Pool::Diagnostics, BYTES)?;
    // SAFETY: both buffers cover BYTES. Separate ExecuteCommandLists calls
    // allow buffer decay to COMMON and promotion to COPY_SOURCE / UAV.
    unsafe {
        let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
        let allocator: ID3D12CommandAllocator = h.device.CreateCommandAllocator(kind).ok()?;
        let copy: ID3D12GraphicsCommandList =
            h.device.CreateCommandList(0, kind, &allocator, None).ok()?;
        copy.CopyBufferRegion(&back, 0, &counters, 0, BYTES);
        copy.Close().ok()?;
        let fence = h.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
        Some(Report {
            counters,
            back,
            _allocator: allocator,
            copy,
            fence,
            readings: Mutex::new(Readings {
                last: [0; WORDS],
                total: [0; USED],
                ticket: 0,
            }),
        })
    }
}

/// Never let an instrumented shader use a missing or repurposed descriptor.
pub(crate) fn show(heap: &crate::descriptor::host::HostHeap, first: u32) -> Option<()> {
    let slot = emit::mesh_report_slot();
    if first + 2 != slot {
        tracing::error!(slot, first, "mesh counts: unexpected view heap layout");
        return None;
    }
    let Some(report) = REPORT.get_or_init(make) else {
        tracing::error!("mesh counts: failed to allocate the report buffers");
        return None;
    };
    heap.raw_uav_at(slot, &report.counters, 0, BYTES);
    Some(())
}

// Accumulate each bucket separately so a 32-bit wrap across samples
// doesn't lose counts. The GPU never waits for a CPU-side reset.
fn accumulate(previous: &mut [u32; WORDS], current: &[u32], total: &mut [u64; USED]) {
    for (i, (&now, last)) in current.iter().zip(previous.iter_mut()).enumerate() {
        let at = i % MESH_REPORT_DWORDS as usize;
        if at < USED {
            total[at] += u64::from(now.wrapping_sub(*last));
            *last = now;
        }
    }
}

impl Report {
    fn sample(&self, h: &crate::host::Host) -> windows::core::Result<[u64; USED]> {
        let mut readings = self.readings.lock().unwrap_or_else(|e| e.into_inner());
        let Readings {
            last,
            total,
            ticket,
        } = &mut *readings;
        // SAFETY: the process owns the list and both buffers. Serialize
        // replay and wait for its signal before mapping the readback.
        unsafe {
            if self.fence.GetCompletedValue() != *ticket {
                return Err(windows::Win32::Foundation::E_FAIL.into());
            }
            *ticket += 1;
            h.run_own(&self.copy, &self.fence, *ticket)?;
            self.fence
                .SetEventOnCompletion(*ticket, windows::Win32::Foundation::HANDLE::default())?;
            h.device.GetDeviceRemovedReason()?;
            let range = D3D12_RANGE {
                Begin: 0,
                End: BYTES as usize,
            };
            let mut data = std::ptr::null_mut();
            self.back.Map(0, Some(&range), Some(&mut data))?;
            let values = std::slice::from_raw_parts(data.cast::<u32>(), WORDS);
            accumulate(last, values, total);
            self.back.Unmap(0, Some(&D3D12_RANGE::default()));
        }
        Ok(*total)
    }
}

pub(crate) fn log() {
    let Some(Some(report)) = REPORT.get() else {
        return;
    };
    let Some(h) = host() else { return };
    let t = match report.sample(h) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "mesh counts: GPU snapshot unavailable");
            return;
        }
    };
    let get = |index: u32| t[index as usize];
    let mode = emit::mesh_exact();
    tracing::info!(
        "mesh counts {} cumulative: groups={} fallback={} vertices={}/{} primitives={}/{}",
        mode.name(),
        get(cell::GROUPS),
        get(cell::FALLBACK_GROUPS),
        get(cell::VERTICES),
        get(cell::VERTICES_DECLARED),
        get(cell::PRIMITIVES),
        get(cell::PRIMITIVES_DECLARED)
    );
    if mode == emit::MeshExact::Verify {
        tracing::info!(
            "mesh verification cumulative: over_max={} unequal={} cut_vertices={} cut_primitives={} cut_indices={}",
            get(cell::OVER_MAX),
            get(cell::UNEQUAL),
            get(cell::CUT_VERTICES),
            get(cell::CUT_PRIMITIVES),
            get(cell::CUT_INDICES)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_bucket_wraps_independently_and_padding_is_skipped() {
        let mut last = [0; WORDS];
        let mut now = last;
        let mut total = [0; USED];
        let v = cell::VERTICES as usize;
        last[v] = u32::MAX - 2;
        now[v] = 3;
        now[MESH_REPORT_DWORDS as usize + v] = 10;
        now[USED] = 55;
        accumulate(&mut last, &now, &mut total);
        accumulate(&mut last, &now, &mut total);
        assert_eq!(total[v], 16);
        assert_eq!(total.iter().sum::<u64>(), 16);
    }
}
