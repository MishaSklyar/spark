use crate::memory::{allocate_page, allocate_page_for_table, map_page_in_table};

#[repr(C, packed)]
struct ElfHeader {
    e_ident: [u8; 16],
    e_type: u16,
    e_machine: u16,
    e_version: u32,
    e_entry: u64,
    e_phoff: u64,
    e_shoff: u64,
    e_flags: u32,
    e_ehsize: u16,
    e_phentsize: u16,
    e_phnum: u16,
    e_shentsize: u16,
    e_shnum: u16,
    e_shstrndx: u16,
}

#[repr(C, packed)]
struct ProgramHeader {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_paddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
}

const PT_LOAD: u32 = 1;

const TEMP_WINDOW: usize = 0xFFFF800000000000;

unsafe fn write_to_phys_page(phys_addr: usize, offset: usize, src: *const u8, len: usize) {
    let current_pml4: u64;
    unsafe {
        core::arch::asm!("mov {}, cr3", out(reg) current_pml4);
        // Map page in current table temporarily as present + writable (0x03)
        map_page_in_table(current_pml4 as usize, TEMP_WINDOW, phys_addr, 0x03);
        // Invalidate TLB for the scratch address
        core::arch::asm!("invlpg [{}]", in(reg) TEMP_WINDOW);
        
        crate::mem::memcpy(
            (TEMP_WINDOW + offset) as *mut u8,
            src,
            len,
        );
    }
}

pub unsafe fn zero_phys_page(phys_addr: usize) {
    let current_pml4: u64;
    unsafe {
        core::arch::asm!("mov {}, cr3", out(reg) current_pml4);
        // Map page in current table temporarily as present + writable (0x03)
        map_page_in_table(current_pml4 as usize, TEMP_WINDOW, phys_addr, 0x03);
        // Invalidate TLB
        core::arch::asm!("invlpg [{}]", in(reg) TEMP_WINDOW);
        
        crate::mem::memset(TEMP_WINDOW as *mut u8, 0, 4096);
    }
}

pub fn debug_dump_page_entry(pml4_addr: usize, virt_addr: usize) {
    let pml4_idx = (virt_addr >> 39) & 0x1FF;
    let pdpt_idx = (virt_addr >> 30) & 0x1FF;
    let pdt_idx  = (virt_addr >> 21) & 0x1FF;
    let pt_idx   = (virt_addr >> 12) & 0x1FF;

    unsafe {
        let pml4 = pml4_addr as *const u64;
        let pml4_entry = *pml4.add(pml4_idx);
        crate::serial::write_serial_str("DEBUG PAGE TABLE DUMP FOR ");
        crate::serial::write_hex(virt_addr as u64);
        crate::serial::write_serial_str(":\n");
        
        // Print PML4 entry
        crate::serial::write_serial_str("  PML4[");
        crate::serial::write_hex(pml4_idx as u64);
        crate::serial::write_serial_str("] = ");
        crate::serial::write_hex(pml4_entry as u64);
        crate::serial::write_serial_str("\n");
        
        if pml4_entry & 1 == 0 { return; }
        let pdpt = (pml4_entry & !0xFFF) as *const u64;
        let pdpt_entry = *pdpt.add(pdpt_idx);
        
        crate::serial::write_serial_str("  PDPT[");
        crate::serial::write_hex(pdpt_idx as u64);
        crate::serial::write_serial_str("] = ");
        crate::serial::write_hex(pdpt_entry as u64);
        crate::serial::write_serial_str("\n");
        
        if pdpt_entry & 1 == 0 { return; }
        let pdt = (pdpt_entry & !0xFFF) as *const u64;
        let pdt_entry = *pdt.add(pdt_idx);
        
        crate::serial::write_serial_str("  PDT[");
        crate::serial::write_hex(pdt_idx as u64);
        crate::serial::write_serial_str("] = ");
        crate::serial::write_hex(pdt_entry as u64);
        crate::serial::write_serial_str("\n");
        
        if pdt_entry & 1 == 0 { return; }
        if pdt_entry & 0x80 != 0 {
            crate::serial::write_serial_str("  (Huge Page 2MB!)\n");
            return;
        }
        
        let pt = (pdt_entry & !0xFFF) as *const u64;
        let pt_entry = *pt.add(pt_idx);
        
        crate::serial::write_serial_str("  PT[");
        crate::serial::write_hex(pt_idx as u64);
        crate::serial::write_serial_str("] = ");
        crate::serial::write_hex(pt_entry as u64);
        crate::serial::write_serial_str("\n");
    }
}

// Creates a new PML4 table, cloning kernel identity map from CR3 (current table)
pub fn create_page_table() -> usize {
    let pml4_phys = allocate_page_for_table().expect("Out of memory for PML4");
    let pml4_virt = pml4_phys as *mut u64;

    unsafe {
        // Zero out the entire PML4 first
        crate::mem::memset(pml4_virt as *mut u8, 0, 4096);

        // Copy the kernel space half (last 256 entries) from the boot PML4.
        let current_pml4: u64;
        core::arch::asm!("mov {}, cr3", out(reg) current_pml4);
        let current_pml4_virt = (current_pml4 & !0xFFF) as *const u64;
        crate::mem::memcpy(
            pml4_virt.add(256) as *mut u8,
            current_pml4_virt.add(256) as *const u8,
            2048,
        );

        // Set up PML4 entry 0 to point to a new PDPT
        let pdpt_phys = allocate_page_for_table().expect("Out of memory for PDPT");
        let pdpt_virt = pdpt_phys as *mut u64;
        crate::mem::memset(pdpt_virt as *mut u8, 0, 4096);
        *pml4_virt.add(0) = pdpt_phys as u64 | 0x7; // present + writable + user

        // Set up PDPT entry 0 to point to a new PDT
        let pdt_phys = allocate_page_for_table().expect("Out of memory for PDT");
        let pdt_virt = pdt_phys as *mut u64;
        crate::mem::memset(pdt_virt as *mut u8, 0, 4096);
        *pdpt_virt.add(0) = pdt_phys as u64 | 0x7; // present + writable + user

        // Copy kernel mappings from boot PDT to the new PDT
        let boot_pdpt = (*current_pml4_virt.add(0) & !0xFFF) as *const u64;
        let boot_pdt = (*boot_pdpt.add(0) & !0xFFF) as *const u64;

        // Copy all kernel PDT entries 0..64 (0MB..128MB): kernel code/data
        // (0-4MB), frame-allocator normal region (4-16MB, used for virtio
        // buffers/page tables via allocate_page()), and kernel heap/frames
        // (16-128MB). Entries 2..7 (4-16MB) were previously skipped, which
        // left that range unmapped in every user process's page table and
        // caused page faults whenever the kernel touched a page allocated
        // via allocate_page() (e.g. virtio-net RX/TX buffers) while running
        // under a user process's CR3.
        for i in 0..64 {
            *pdt_virt.add(i) = *boot_pdt.add(i);
        }
    }

    pml4_phys
}

// Load ELF executable data, create a page table, load segments, and allocate user stack
// Returns (pml4_phys, entry_point, user_rsp)
pub fn load_elf(elf_data: &[u8], argv: &[alloc::string::String], envp: &[alloc::string::String]) -> Option<(usize, usize, usize)> {
    if elf_data.len() < core::mem::size_of::<ElfHeader>() {
        return None;
    }

    let eh = unsafe { &*(elf_data.as_ptr() as *const ElfHeader) };

    // Check ELF magic number [0x7f, 'E', 'L', 'F']
    if eh.e_ident[0..4] != [0x7F, b'E', b'L', b'F'] {
        crate::serial::write_serial_str("ELF Magic check failed!\n");
        return None;
    }

    let pml4 = create_page_table();

    let mut load_bias = 0;
    if eh.e_type == 3 { // ET_DYN (PIE / Shared Object)
        load_bias = 0x555555554000;
        if crate::serial::is_verbose() {
            crate::serial::write_serial_str("load_elf: PIE executable detected, using load bias: ");
            crate::serial::write_hex(load_bias as u64);
            crate::serial::write_serial_str("\n");
        }
    }

    // Loop through program headers to load PT_LOAD segments and check PT_INTERP
    let ph_size = eh.e_phentsize as usize;
    let ph_count = eh.e_phnum as usize;
    let mut ph_offset = eh.e_phoff as usize;

    let mut interpreter_path = None;
    let mut phdr_vaddr = 0;

    for _ in 0..ph_count {
        if ph_offset + ph_size > elf_data.len() {
            return None;
        }

        let ph = unsafe { &*(elf_data.as_ptr().add(ph_offset) as *const ProgramHeader) };

        if ph.p_type == 5 { // PT_PHDR
            phdr_vaddr = ph.p_vaddr;
        }

        if ph.p_type == 3 { // PT_INTERP
            let offset = ph.p_offset as usize;
            let filesz = ph.p_filesz as usize;
            if offset + filesz <= elf_data.len() {
                let path_bytes = &elf_data[offset..(offset + filesz)];
                let path_str = core::str::from_utf8(path_bytes).unwrap_or("").trim_matches('\0');
                interpreter_path = Some(alloc::string::String::from(path_str));
            }
        }

        if ph.p_type == PT_LOAD {
            let vaddr = load_bias + ph.p_vaddr as usize;
            let memsz = ph.p_memsz as usize;
            let filesz = ph.p_filesz as usize;
            let file_offset = ph.p_offset as usize;

            if crate::serial::is_verbose() {
                crate::serial::write_serial_str("load_elf: loading PT_LOAD segment vaddr: ");
                crate::serial::write_hex(vaddr as u64);
                crate::serial::write_serial_str(", memsz: ");
                crate::serial::write_hex(memsz as u64);
                crate::serial::write_serial_str("\n");
            }

            // Allocate and map pages for the segment
            let start_vaddr = vaddr & !0xFFF;
            let end_vaddr = (vaddr + memsz + 0xFFF) & !0xFFF;

            let mut cur_vaddr = start_vaddr;
            while cur_vaddr < end_vaddr {
                if get_page_phys_addr(pml4, cur_vaddr).is_none() {
                    let phys = allocate_page().expect("Out of memory for segment page");
                    unsafe {
                        zero_phys_page(phys);
                        // Map as present + writable + user
                        map_page_in_table(pml4, cur_vaddr, phys, 0x07);
                    }
                }
                cur_vaddr += 4096;
            }

            // Copy data to segment using the temporary mapping window
            let mut bytes_copied = 0;
            while bytes_copied < filesz {
                let vaddr_offset = vaddr + bytes_copied;
                let page_vaddr = vaddr_offset & !0xFFF;
                let page_offset = vaddr_offset % 4096;
                let copy_len = core::cmp::min(filesz - bytes_copied, 4096 - page_offset);

                let phys_addr = get_page_phys_addr(pml4, page_vaddr).unwrap();
                unsafe {
                    write_to_phys_page(
                        phys_addr,
                        page_offset,
                        elf_data.as_ptr().add(file_offset + bytes_copied),
                        copy_len,
                    );
                }

                bytes_copied += copy_len;
            }
        }

        ph_offset += ph_size;
    }

    if phdr_vaddr == 0 {
        // Find the first PT_LOAD segment vaddr
        let mut ph_offset_tmp = eh.e_phoff as usize;
        for _ in 0..ph_count {
            let ph = unsafe { &*(elf_data.as_ptr().add(ph_offset_tmp) as *const ProgramHeader) };
            if ph.p_type == PT_LOAD {
                phdr_vaddr = ph.p_vaddr + eh.e_phoff;
                break;
            }
            ph_offset_tmp += ph_size;
        }
    }

    let final_phdr = load_bias as u64 + phdr_vaddr;
    let mut interp_base = 0;
    let mut final_entry_point = load_bias + eh.e_entry as usize;

    if let Some(ref path) = interpreter_path {
        if crate::serial::is_verbose() {
            crate::serial::write_serial_str("load_elf: loading interpreter: ");
            crate::serial::write_serial_str(path);
            crate::serial::write_serial_str("\n");
        }
        if let Some(interp_file) = crate::vfs::vfs_open(path) {
            let fs = crate::ext4::get_fs();
            let inode = fs.read_inode(interp_file.inode_num);
            let interp_data = fs.read_file(&inode);

            if interp_data.len() >= core::mem::size_of::<ElfHeader>() {
                let interp_eh = unsafe { &*(interp_data.as_ptr() as *const ElfHeader) };
                if interp_eh.e_ident[0..4] == [0x7F, b'E', b'L', b'F'] {
                    interp_base = 0x7fc000000000;
                    final_entry_point = interp_base + interp_eh.e_entry as usize;

                    // Load interpreter segments
                    let interp_ph_size = interp_eh.e_phentsize as usize;
                    let interp_ph_count = interp_eh.e_phnum as usize;
                    let mut interp_ph_offset = interp_eh.e_phoff as usize;

                    for _ in 0..interp_ph_count {
                        if interp_ph_offset + interp_ph_size <= interp_data.len() {
                            let ph = unsafe { &*(interp_data.as_ptr().add(interp_ph_offset) as *const ProgramHeader) };
                            if ph.p_type == PT_LOAD {
                                let vaddr = interp_base + ph.p_vaddr as usize;
                                let memsz = ph.p_memsz as usize;
                                let filesz = ph.p_filesz as usize;
                                let file_offset = ph.p_offset as usize;

                                let start_vaddr = vaddr & !0xFFF;
                                let end_vaddr = (vaddr + memsz + 0xFFF) & !0xFFF;

                                let mut cur_vaddr = start_vaddr;
                                while cur_vaddr < end_vaddr {
                                    if get_page_phys_addr(pml4, cur_vaddr).is_none() {
                                        let phys = allocate_page().expect("Out of memory for interpreter page");
                                        unsafe {
                                            zero_phys_page(phys);
                                            map_page_in_table(pml4, cur_vaddr, phys, 0x07);
                                        }
                                    }
                                    cur_vaddr += 4096;
                                }

                                let mut bytes_copied = 0;
                                while bytes_copied < filesz {
                                    let vaddr_offset = vaddr + bytes_copied;
                                    let page_vaddr = vaddr_offset & !0xFFF;
                                    let page_offset = vaddr_offset % 4096;
                                    let copy_len = core::cmp::min(filesz - bytes_copied, 4096 - page_offset);

                                    let phys_addr = get_page_phys_addr(pml4, page_vaddr).unwrap();
                                    unsafe {
                                        write_to_phys_page(
                                            phys_addr,
                                            page_offset,
                                            interp_data.as_ptr().add(file_offset + bytes_copied),
                                            copy_len,
                                        );
                                    }
                                    bytes_copied += copy_len;
                                }
                            }
                        }
                        interp_ph_offset += interp_ph_size;
                    }
                }
            }
        }
    }

    // Allocate user stack at 0x7FFFFFFF000 (8 pages = 32KB stack)
    let stack_top = 0x80000000usize;
    let stack_pages = 8;
    let mut top_stack_phys = 0;
    for i in 1..=stack_pages {
        let vaddr = stack_top - i * 4096;
        let phys = allocate_page().expect("Out of memory for user stack");
        unsafe {
            zero_phys_page(phys);
            map_page_in_table(pml4, vaddr, phys, 0x07);
        }
        if i == 1 {
            top_stack_phys = phys;
        }
    }

    // Build the stack page structure with argv, envp, and auxv
    let (stack_buf, rsp_offset) = build_stack_page(
        argv,
        envp,
        final_phdr,
        eh.e_phentsize as u64,
        eh.e_phnum as u64,
        interp_base as u64,
        (load_bias as u64) + eh.e_entry,
    );
    unsafe {
        write_to_phys_page(top_stack_phys, 0, stack_buf.as_ptr(), 4096);
    }
    let user_rsp = 0x7FFFF000 + rsp_offset;

    if crate::serial::is_verbose() {
        debug_dump_page_entry(pml4, final_entry_point);
    }

    Some((pml4, final_entry_point, user_rsp))
}

fn build_stack_page(
    argv: &[alloc::string::String],
    envp: &[alloc::string::String],
    phdr: u64,
    phent: u64,
    phnum: u64,
    base: u64,
    entry: u64,
) -> ([u8; 4096], usize) {
    let mut page = [0u8; 4096];
    let mut str_pos = 4096;
    let page_vaddr = 0x7FFFF000;
    
    let mut argv_vaddrs = alloc::vec::Vec::new();
    for arg in argv {
        let arg_bytes = arg.as_bytes();
        let len = arg_bytes.len() + 1; // null-terminated
        str_pos -= len;
        page[str_pos..str_pos + arg_bytes.len()].copy_from_slice(arg_bytes);
        page[str_pos + arg_bytes.len()] = 0;
        argv_vaddrs.push(page_vaddr + str_pos);
    }
    
    let mut envp_vaddrs = alloc::vec::Vec::new();
    for env in envp {
        let env_bytes = env.as_bytes();
        let len = env_bytes.len() + 1;
        str_pos -= len;
        page[str_pos..str_pos + env_bytes.len()].copy_from_slice(env_bytes);
        page[str_pos + env_bytes.len()] = 0;
        envp_vaddrs.push(page_vaddr + str_pos);
    }
    
    str_pos = str_pos & !7; // Align to 8 bytes boundary
    
    // Increased space to accommodate dynamic auxv
    let stack_layout_size = 8 + (argv.len() + 1) * 8 + (envp.len() + 1) * 8 + 160;
    let rsp_offset = (str_pos - stack_layout_size) & !15; // Align to 16 bytes boundary
    
    let mut write_pos = rsp_offset;
    
    // 1. argc
    unsafe {
        let ptr = page.as_mut_ptr().add(write_pos) as *mut u64;
        *ptr = argv.len() as u64;
    }
    write_pos += 8;
    
    // 2. argv pointers
    for vaddr in argv_vaddrs {
        unsafe {
            let ptr = page.as_mut_ptr().add(write_pos) as *mut u64;
            *ptr = vaddr as u64;
        }
        write_pos += 8;
    }
    unsafe {
        let ptr = page.as_mut_ptr().add(write_pos) as *mut u64;
        *ptr = 0;
    }
    write_pos += 8;
    
    // 3. envp pointers
    for vaddr in envp_vaddrs {
        unsafe {
            let ptr = page.as_mut_ptr().add(write_pos) as *mut u64;
            *ptr = vaddr as u64;
        }
        write_pos += 8;
    }
    unsafe {
        let ptr = page.as_mut_ptr().add(write_pos) as *mut u64;
        *ptr = 0;
    }
    write_pos += 8;
    
    // 4. Auxiliary Vector (auxv)
    let mut auxv = alloc::vec::Vec::new();
    
    if phdr != 0 {
        auxv.push((3, phdr)); // AT_PHDR = 3
        auxv.push((4, phent)); // AT_PHENT = 4
        auxv.push((5, phnum)); // AT_PHNUM = 5
    }
    auxv.push((6, 4096)); // AT_PAGESZ = 6
    if base != 0 {
        auxv.push((7, base)); // AT_BASE = 7
    }
    auxv.push((9, entry)); // AT_ENTRY = 9
    
    for (type_id, val) in auxv {
        unsafe {
            let ptr = page.as_mut_ptr().add(write_pos) as *mut u64;
            *ptr = type_id;
            *ptr.add(1) = val;
        }
        write_pos += 16;
    }
    
    // AT_NULL = 0, value = 0
    unsafe {
        let ptr = page.as_mut_ptr().add(write_pos) as *mut u64;
        *ptr = 0;
        *ptr.add(1) = 0;
    }
    write_pos += 16;
    
    (page, rsp_offset)
}

// Walk page table to find the physical address mapped to a virtual address
pub(crate) fn get_page_phys_addr(pml4_addr: usize, virt_addr: usize) -> Option<usize> {
    let pml4_idx = (virt_addr >> 39) & 0x1FF;
    let pdpt_idx = (virt_addr >> 30) & 0x1FF;
    let pdt_idx  = (virt_addr >> 21) & 0x1FF;
    let pt_idx   = (virt_addr >> 12) & 0x1FF;

    unsafe {
        let pml4 = pml4_addr as *const u64;
        let pml4_entry = *pml4.add(pml4_idx);
        if pml4_entry & 1 == 0 { return None; }
        
        let pdpt = (pml4_entry & !0xFFF) as *const u64;
        let pdpt_entry = *pdpt.add(pdpt_idx);
        if pdpt_entry & 1 == 0 { return None; }
        if pdpt_entry & 0x80 != 0 {
            // 1GB huge page
            let phys = (pdpt_entry & !0x3FFFFFFF) as usize + (virt_addr & 0x3FFFFFFF);
            return Some(phys);
        }

        let pdt = (pdpt_entry & !0xFFF) as *const u64;
        let pdt_entry = *pdt.add(pdt_idx);
        if pdt_entry & 1 == 0 { return None; }
        if pdt_entry & 0x80 != 0 {
            // 2MB huge page
            let phys = (pdt_entry & !0x1FFFFF) as usize + (virt_addr & 0x1FFFFF);
            return Some(phys);
        }

        let pt = (pdt_entry & !0xFFF) as *const u64;
        let pt_entry = *pt.add(pt_idx);
        if pt_entry & 1 == 0 { return None; }

        Some((pt_entry & !0xFFF) as usize + (virt_addr & 0xFFF))
    }
}
