use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicBool, Ordering};
use core::cell::UnsafeCell;

// --- Spinlock implementation ---
pub struct Spinlock<T> {
    lock: AtomicBool,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for Spinlock<T> {}
unsafe impl<T: Send> Send for Spinlock<T> {}

impl<T> Spinlock<T> {
    pub const fn new(data: T) -> Self {
        Self {
            lock: AtomicBool::new(false),
            data: UnsafeCell::new(data),
        }
    }

    pub fn lock(&self) -> SpinlockGuard<T> {
        while self.lock.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            core::hint::spin_loop();
        }
        SpinlockGuard { spinlock: self }
    }
}

pub struct SpinlockGuard<'a, T> {
    spinlock: &'a Spinlock<T>,
}

impl<'a, T> core::ops::Deref for SpinlockGuard<'a, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.spinlock.data.get() }
    }
}

impl<'a, T> core::ops::DerefMut for SpinlockGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.spinlock.data.get() }
    }
}

impl<'a, T> Drop for SpinlockGuard<'a, T> {
    fn drop(&mut self) {
        self.spinlock.lock.store(false, Ordering::Release);
    }
}

// --- Physical Frame Allocator ---
// Manages physical pages in the 4MB - 128MB range.
// 124MB / 4KB = 31744 pages.
const MEMORY_START: usize = 0x400000; // 4MB
const MEMORY_END: usize = 0x8000000;  // 128MB
const PAGE_SIZE: usize = 4096;
const NUM_PAGES: usize = (MEMORY_END - MEMORY_START) / PAGE_SIZE;
const BITMAP_SIZE: usize = NUM_PAGES / 64; // 496 u64s

struct FrameAllocator {
    bitmap: [u64; BITMAP_SIZE],
}

impl FrameAllocator {
    const fn new() -> Self {
        let mut bitmap = [0; BITMAP_SIZE];
        // Mark 16MB..32MB (words 48..112) as allocated (!0) to reserve it for the heap
        let mut i = 48;
        while i < 112 {
            bitmap[i] = !0;
            i += 1;
        }
        Self { bitmap }
    }

    fn allocate_frame(&mut self) -> Option<usize> {
        for i in 0..BITMAP_SIZE {
            if self.bitmap[i] != !0 {
                // There is a free bit (0 in bitmap). Find it by inverting.
                let bit = (!self.bitmap[i]).trailing_zeros() as usize;
                self.bitmap[i] |= 1 << bit;
                let page_idx = i * 64 + bit;
                return Some(MEMORY_START + page_idx * PAGE_SIZE);
            }
        }
        None
    }

    fn allocate_frame_above_16mb(&mut self) -> Option<usize> {
        // 16MB is MEMORY_START + 12MB.
        // 12MB / 4KB = 3072 pages.
        // 3072 / 64 = 48 words.
        let start_word = 3072 / 64;
        for i in start_word..BITMAP_SIZE {
            if self.bitmap[i] != !0 {
                let bit = (!self.bitmap[i]).trailing_zeros() as usize;
                self.bitmap[i] |= 1 << bit;
                let page_idx = i * 64 + bit;
                return Some(MEMORY_START + page_idx * PAGE_SIZE);
            }
        }
        None
    }

    // Scans for `n` consecutive free bits (bit-level, not word-level, since
    // vring layouts need contiguous multi-page physical regions but rarely
    // more than a page or two).
    fn allocate_contiguous(&mut self, n: usize) -> Option<usize> {
        if n == 0 {
            return None;
        }
        let mut run_start = 0usize;
        let mut run_len = 0usize;
        for page_idx in 3072..NUM_PAGES {
            let word = page_idx / 64;
            let bit = page_idx % 64;
            let free = self.bitmap[word] & (1 << bit) == 0;
            if free {
                if run_len == 0 {
                    run_start = page_idx;
                }
                run_len += 1;
                if run_len == n {
                    for i in run_start..run_start + n {
                        self.bitmap[i / 64] |= 1 << (i % 64);
                    }
                    return Some(MEMORY_START + run_start * PAGE_SIZE);
                }
            } else {
                run_len = 0;
            }
        }
        None
    }

    fn free_frame(&mut self, addr: usize) {
        if addr < MEMORY_START || addr >= MEMORY_END {
            return;
        }
        let page_idx = (addr - MEMORY_START) / PAGE_SIZE;
        let word = page_idx / 64;
        let bit = page_idx % 64;
        self.bitmap[word] &= !(1 << bit);
    }
}

static PHYSICAL_ALLOCATOR: Spinlock<FrameAllocator> = Spinlock::new(FrameAllocator::new());

pub fn allocate_page() -> Option<usize> {
    PHYSICAL_ALLOCATOR.lock().allocate_frame()
}

pub fn allocate_page_for_table() -> Option<usize> {
    PHYSICAL_ALLOCATOR.lock().allocate_frame_above_16mb()
}

/// Allocate `n` physically contiguous 4KB pages (identity-mapped, so the
/// returned address is usable directly as a pointer). Used by virtio
/// virtqueues, whose desc/avail/used rings must live in one contiguous
/// physical region referenced by a single PFN.
pub fn allocate_contiguous_pages(n: usize) -> Option<usize> {
    PHYSICAL_ALLOCATOR.lock().allocate_contiguous(n)
}

pub fn free_page(addr: usize) {
    PHYSICAL_ALLOCATOR.lock().free_frame(addr);
}

/// Total physical RAM (bytes) managed by the frame allocator, for
/// sys_sysinfo / /proc/meminfo.
pub fn total_managed_bytes() -> usize {
    NUM_PAGES * PAGE_SIZE
}

/// Free physical RAM (bytes) currently unallocated, for sys_sysinfo /
/// /proc/meminfo.
pub fn free_managed_bytes() -> usize {
    let alloc = PHYSICAL_ALLOCATOR.lock();
    let mut free_pages = 0usize;
    for word in alloc.bitmap.iter() {
        free_pages += word.count_zeros() as usize;
    }
    free_pages * PAGE_SIZE
}

// --- Kernel Heap Allocator ---
// We manage a heap range from 16MB to 32MB physical memory (pre-mapped in identity mapping).
const HEAP_START: usize = 0x1000000; // 16MB
const HEAP_SIZE: usize = 0x1000000;  // 16MB (up to 32MB)

#[repr(C)]
struct HeapHeader {
    size: usize,
    next: *mut HeapHeader,
    free: bool,
}

struct Heap {
    initialized: bool,
}

impl Heap {
    const fn new() -> Self {
        Self { initialized: false }
    }

    unsafe fn init(&mut self) {
        let head = HEAP_START as *mut HeapHeader;
        (*head).size = HEAP_SIZE - core::mem::size_of::<HeapHeader>();
        (*head).next = core::ptr::null_mut();
        (*head).free = true;
        self.initialized = true;
    }

    unsafe fn alloc(&mut self, layout: Layout) -> *mut u8 {
        if !self.initialized {
            self.init();
        }

        let align = core::cmp::max(layout.align(), core::mem::align_of::<HeapHeader>());
        let header_align = core::mem::align_of::<HeapHeader>();
        let size = (layout.size() + header_align - 1) & !(header_align - 1);

        let mut current = HEAP_START as *mut HeapHeader;
        while !current.is_null() {
            if (*current).free {
                // Calculate alignment offset for user data
                let data_addr = (current as usize) + core::mem::size_of::<HeapHeader>();
                let aligned_addr = (data_addr + align - 1) & !(align - 1);
                let padding = aligned_addr - data_addr;
                let needed = size + padding;

                if (*current).size >= needed {
                    // Split block if there is enough space for another header + some data
                    let min_split = core::mem::size_of::<HeapHeader>() + 32;
                    if (*current).size - needed >= min_split {
                        let next_block = (aligned_addr + size) as *mut HeapHeader;
                        (*next_block).size = (*current).size - needed - core::mem::size_of::<HeapHeader>();
                        (*next_block).next = (*current).next;
                        (*next_block).free = true;

                        (*current).size = needed;
                        (*current).next = next_block;
                    }

                    (*current).free = false;
                    return aligned_addr as *mut u8;
                }
            }
            current = (*current).next;
        }

        core::ptr::null_mut()
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }

        // Find the block header corresponding to the pointer
        // The header is located somewhere before `ptr`.
        let mut current = HEAP_START as *mut HeapHeader;
        while !current.is_null() {
            let data_addr = (current as usize) + core::mem::size_of::<HeapHeader>();
            if ptr as usize >= data_addr && (ptr as usize) < data_addr + (*current).size {
                (*current).free = true;
                break;
            }
            current = (*current).next;
        }

        // Coalesce consecutive free blocks
        let mut current = HEAP_START as *mut HeapHeader;
        while !current.is_null() {
            let next = (*current).next;
            if !next.is_null() && (*current).free && (*next).free {
                (*current).size += core::mem::size_of::<HeapHeader>() + (*next).size;
                (*current).next = (*next).next;
            } else {
                current = next;
            }
        }
    }
}

pub struct LockedHeap {
    inner: Spinlock<Heap>,
}

impl LockedHeap {
    pub const fn new() -> Self {
        Self {
            inner: Spinlock::new(Heap::new()),
        }
    }
}

unsafe impl GlobalAlloc for LockedHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.inner.lock().alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        self.inner.lock().dealloc(ptr)
    }
}

#[global_allocator]
pub static ALLOCATOR: LockedHeap = LockedHeap::new();

pub unsafe fn map_page_in_table(pml4_addr: usize, virt_addr: usize, phys_addr: usize, flags: u64) {
    let pml4_idx = (virt_addr >> 39) & 0x1FF;
    let pdpt_idx = (virt_addr >> 30) & 0x1FF;
    let pdt_idx  = (virt_addr >> 21) & 0x1FF;
    let pt_idx   = (virt_addr >> 12) & 0x1FF;

    let pml4 = pml4_addr as *mut u64;

    unsafe {
        // 1. Get/Create PDPT
        if *pml4.add(pml4_idx) & 1 == 0 {
            let new_table = allocate_page_for_table().unwrap();
            crate::mem::memset(new_table as *mut u8, 0, 4096);
            *pml4.add(pml4_idx) = new_table as u64 | 0x7; // present + writable + user
        }
        let pdpt = (*pml4.add(pml4_idx) & !0xFFF) as *mut u64;

        // 2. Get/Create PDT
        if *pdpt.add(pdpt_idx) & 1 == 0 {
            let new_table = allocate_page_for_table().unwrap();
            crate::mem::memset(new_table as *mut u8, 0, 4096);
            *pdpt.add(pdpt_idx) = new_table as u64 | 0x7;
        }
        let pdt = (*pdpt.add(pdpt_idx) & !0xFFF) as *mut u64;

        // Check if PDT entry is a huge page
        let pdt_entry = *pdt.add(pdt_idx);
        if pdt_entry & 1 != 0 && pdt_entry & 0x80 != 0 {
            crate::serial::write_serial_str("map_page_in_table: ERROR: PDT entry is huge page! virt_addr: ");
            crate::serial::write_hex(virt_addr as u64);
            crate::serial::write_serial_str(", pdt_idx: ");
            crate::serial::write_hex(pdt_idx as u64);
            crate::serial::write_serial_str(", pdt_entry: ");
            crate::serial::write_hex(pdt_entry);
            crate::serial::write_serial_str("\n");
            panic!("PDT entry is huge page");
        }

        // 3. Get/Create PT
        if *pdt.add(pdt_idx) & 1 == 0 {
            let new_table = allocate_page_for_table().unwrap();
            crate::mem::memset(new_table as *mut u8, 0, 4096);
            *pdt.add(pdt_idx) = new_table as u64 | 0x7;
        }
        let pt = (*pdt.add(pdt_idx) & !0xFFF) as *mut u64;

        // 4. Map physical page
        *pt.add(pt_idx) = phys_addr as u64 | flags;
    }
}

pub unsafe fn clone_user_page_table(old_pml4_phys: usize) -> usize {
    const TEMP_WINDOW: usize = 0xFFFF800000000000;
    let new_pml4_phys = crate::elf::create_page_table();
    let old_pml4 = old_pml4_phys as *const u64;
    
    let current_pml4: u64;
    unsafe {
        core::arch::asm!("mov {}, cr3", out(reg) current_pml4);
    }
    
    for pml4_idx in 0..256 {
        let pml4_entry = unsafe { *old_pml4.add(pml4_idx) };
        if pml4_entry & 1 == 0 {
            continue;
        }
        
        let old_pdpt = (pml4_entry & !0xFFF) as *const u64;
        
        for pdpt_idx in 0..512 {
            let pdpt_entry = unsafe { *old_pdpt.add(pdpt_idx) };
            if pdpt_entry & 1 == 0 {
                continue;
            }
            
            if pdpt_entry & 0x80 != 0 {
                continue;
            }
            
            let old_pdt = (pdpt_entry & !0xFFF) as *const u64;
            
            for pdt_idx in 0..512 {
                let pdt_entry = unsafe { *old_pdt.add(pdt_idx) };
                if pdt_entry & 1 == 0 {
                    continue;
                }
                
                if pdt_entry & 0x80 != 0 {
                    continue;
                }
                
                let old_pt = (pdt_entry & !0xFFF) as *const u64;
                
                for pt_idx in 0..512 {
                    let pt_entry = unsafe { *old_pt.add(pt_idx) };
                    if pt_entry & 1 == 0 {
                        continue;
                    }
                    
                    let virt_addr = (pml4_idx << 39) 
                                  | (pdpt_idx << 30) 
                                  | (pdt_idx << 21) 
                                  | (pt_idx << 12);
                    
                    if virt_addr < 0x08000000 {
                        continue;
                    }
                    
                    let old_phys = (pt_entry & !0xFFF) as usize;
                    
                    if let Some(new_phys) = crate::memory::allocate_page() {
                        unsafe {
                            map_page_in_table(current_pml4 as usize, TEMP_WINDOW, old_phys, 0x03);
                            map_page_in_table(current_pml4 as usize, TEMP_WINDOW + 4096, new_phys, 0x03);
                            
                            core::arch::asm!("invlpg [{}]", in(reg) TEMP_WINDOW);
                            core::arch::asm!("invlpg [{}]", in(reg) (TEMP_WINDOW + 4096));
                            
                            crate::mem::memcpy(
                                (TEMP_WINDOW + 4096) as *mut u8,
                                TEMP_WINDOW as *const u8,
                                4096
                            );
                            
                            let flags = pt_entry & 0xFFF;
                            map_page_in_table(new_pml4_phys, virt_addr, new_phys, flags);
                        }
                    } else {
                        panic!("OOM during cloning page table");
                    }
                }
            }
        }
    }
    
    new_pml4_phys
}
