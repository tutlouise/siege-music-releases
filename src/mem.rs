//! Counts the bytes the program has allocated and not freed yet (two relaxed atomic
//! adds per allocation: free in practice). The selftest prints it next to the private
//! memory Windows reports, to tell our own data from allocator slack and system parts.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

pub struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        LIVE.fetch_add(new as isize - l.size() as isize, Ordering::Relaxed);
        unsafe { System.realloc(p, l, new) }
    }
}

/// Committed memory by kind (MB): private (heap, stacks, ...), mapped (sections:
/// window buffers, shared memory) and image (DLL/exe pages written to), plus the five
/// biggest private blocks - to see where non-heap memory goes.
pub fn regions() -> String {
    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let (mut private, mut mapped, mut image) = (0usize, 0usize, 0usize);
    let mut blocks: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut addr = 0usize;
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    while unsafe { VirtualQuery(Some(addr as *const _), &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0 {
        if mbi.State == MEM_COMMIT {
            if mbi.Type == MEM_PRIVATE {
                private += mbi.RegionSize;
                *blocks.entry(mbi.AllocationBase as usize).or_default() += mbi.RegionSize;
            } else if mbi.Type == MEM_MAPPED {
                mapped += mbi.RegionSize;
            } else if mbi.Type == MEM_IMAGE {
                image += mbi.RegionSize;
            }
        }
        let next = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if next <= addr {
            break;
        }
        addr = next;
    }
    let mut big: Vec<usize> = blocks.into_values().collect();
    big.sort_unstable_by(|a, b| b.cmp(a));
    let mb = |x: usize| x as f64 / 1048576.0;
    let top: Vec<String> = big.iter().take(6).map(|b| format!("{:.1}", mb(*b))).collect();
    format!("\"private {:.1} (in {} blocks; biggest {}) mapped {:.1} image {:.1}\"", mb(private), big.len(), top.join("/"), mb(mapped), mb(image))
}

/// Live heap bytes, in MB.
pub fn live_mb() -> f64 {
    LIVE.load(Ordering::Relaxed).max(0) as f64 / 1048576.0
}
