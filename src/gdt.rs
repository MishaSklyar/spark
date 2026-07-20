#[repr(C, packed)]
pub struct Tss {
    reserved_1: u32,
    pub rsp: [u64; 3], // rsp0, rsp1, rsp2
    reserved_2: u64,
    pub ist: [u64; 7], // ist1..ist7
    reserved_3: u64,
    reserved_4: u32,
    pub iopb_offset: u16,
}

impl Tss {
    pub const fn new() -> Self {
        Self {
            reserved_1: 0,
            rsp: [0; 3],
            reserved_2: 0,
            ist: [0; 7],
            reserved_3: 0,
            reserved_4: 0,
            iopb_offset: 104, // Size of TSS, meaning no IOPB
        }
    }
}

// Global GDT and TSS
static mut TSS: Tss = Tss::new();
static mut GDT: [u64; 8] = [0; 8];

#[repr(C, packed)]
struct GdtDescriptor {
    limit: u16,
    base: u64,
}

pub fn init_gdt() {
    unsafe {
        // 0: Null
        GDT[0] = 0;
        // 1: Kernel Code (Selector 0x08)
        GDT[1] = (1 << 43) | (1 << 44) | (1 << 47) | (1 << 53); // Executable, Descriptor type (1), Present, 64-bit long mode
        // 2: Kernel Data (Selector 0x10)
        GDT[2] = (1 << 41) | (1 << 44) | (1 << 47); // Writable, Descriptor type (1), Present
        // 3: User Data (Selector 0x18 | 3 = 0x1B)
        GDT[3] = (1 << 41) | (1 << 44) | (3 << 45) | (1 << 47); // Writable, Descriptor type (1), DPL=3, Present
        // 4: User Code (Selector 0x20 | 3 = 0x23)
        GDT[4] = (1 << 43) | (1 << 44) | (3 << 45) | (1 << 47) | (1 << 53); // Executable, Descriptor type (1), DPL=3, Present, 64-bit long mode

        // Set up TSS (Selector 0x28)
        let tss_addr = core::ptr::addr_of!(TSS) as u64;
        let tss_limit = (core::mem::size_of::<Tss>() - 1) as u64;

        // TSS descriptor is 16 bytes (takes 2 slots in GDT)
        GDT[5] = (tss_limit & 0xFFFF)
            | ((tss_addr & 0xFFFFFF) << 16)
            | (0x8900 << 32) // Type: 64-bit TSS (available), DPL=0, Present
            | (((tss_addr >> 24) & 0xFF) << 56);
        GDT[6] = tss_addr >> 32;

        // Load GDT
        let gdt_ptr = core::ptr::addr_of_mut!(GDT);
        let gdtr = GdtDescriptor {
            limit: (core::mem::size_of::<[u64; 8]>() - 1) as u16,
            base: gdt_ptr as u64,
        };

        core::arch::asm!(
            "lgdt [{}]",
            "mov ax, 0x10",
            "mov ds, ax",
            "mov es, ax",
            "mov ss, ax",
            "mov fs, ax",
            "mov gs, ax",
            // Reload code segment selector (0x08) using far return trick
            "push 0x08",
            "lea rax, [2f + rip]",
            "push rax",
            "retfq",
            "2:",
            in(reg) &gdtr,
            out("rax") _,
            options(readonly, nostack)
        );

        // Enable SCE (System Call Extensions) in EFER
        core::arch::asm!(
            "rdmsr",
            "or eax, 1",
            "wrmsr",
            in("ecx") 0xC0000080u32,
            out("eax") _,
            out("edx") _,
        );

        // Set STAR MSR (0xC0000081)
        // Bits 32-47: Kernel CS (0x08)
        // Bits 48-63: User CS/SS Base (0x10 | 3 = 0x13)
        let star = ((0x13u64) << 48) | ((0x08u64) << 32);
        let star_low = star as u32;
        let star_high = (star >> 32) as u32;
        core::arch::asm!(
            "wrmsr",
            in("ecx") 0xC0000081u32,
            in("eax") star_low,
            in("edx") star_high,
        );

        // Set LSTAR MSR (0xC0000082) with the handler address
        let lstar = syscall_entry as usize as u64;
        let lstar_low = lstar as u32;
        let lstar_high = (lstar >> 32) as u32;
        core::arch::asm!(
            "wrmsr",
            in("ecx") 0xC0000082u32,
            in("eax") lstar_low,
            in("edx") lstar_high,
        );

        // Set SFMASK MSR (0xC0000084) to mask Interrupt Flag (0x200)
        let sfmask = 0x200u32;
        core::arch::asm!(
            "wrmsr",
            in("ecx") 0xC0000084u32,
            in("eax") sfmask,
            in("edx") 0u32,
        );

        // Load TSS selector (0x28)
        core::arch::asm!("ltr ax", in("ax") 0x28u16);
    }
}

unsafe extern "C" {
    fn syscall_entry();
}

#[unsafe(no_mangle)]
pub static mut CURRENT_KERNEL_STACK: u64 = 0;

#[unsafe(no_mangle)]
pub static mut KERNEL_STACK_TEMP: u64 = 0;

pub fn set_kernel_stack(stack_ptr: u64) {
    unsafe {
        TSS.rsp[0] = stack_ptr;
        CURRENT_KERNEL_STACK = stack_ptr;
    }
}
