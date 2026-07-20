.global _start
.global _start64
.global common_interrupt_handler
.global switch_context

.section .multiboot_header, "a"
.align 4
multiboot_header:
    .long 0x1BADB002              /* magic number */
    .long 0x00000003              /* flags: page align, memory info */
    .long -(0x1BADB002 + 0x00000003) /* checksum */

.section .text
.code32
_start:
    /* Disable interrupts */
    cli

    /* Initialize temporary 32-bit stack */
    mov $stack_top, %esp

    /* Push multiboot info structure pointer (ebx) and magic number (eax) */
    /* We'll save them in registers first so they aren't lost when we switch modes */
    mov %eax, %edi /* magic in edi */
    mov %ebx, %esi /* multiboot info pointer in esi */

    /* Check if booted by multiboot */
    cmp $0x2BADB002, %edi
    jne .no_multiboot

    /* Enable physical-address extension (PAE) */
    mov %cr4, %eax
    or $(1 << 5), %eax            /* CR4.PAE = 1 */
    mov %eax, %cr4

    /* Load PML4 (Page Map Level 4) address into CR3 */
    mov $p4_table, %eax
    mov %eax, %cr3

    /* Enable long mode in EFER MSR */
    mov $0xC0000080, %ecx
    rdmsr
    or $(1 << 8), %eax            /* EFER.LME = 1 */
    wrmsr

    /* Enable paging and protected mode */
    mov %cr0, %eax
    or $(1 << 31) | (1 << 0), %eax /* CR0.PG = 1, CR0.PE = 1 */
    mov %eax, %cr0

    /* Load 64-bit GDT */
    lgdt gdt64_pointer

    /* Far jump to 64-bit code segment */
    ljmp $0x08, $_start64

.no_multiboot:
    /* Write "ERR: No Multiboot" to VGA buffer and halt */
    movl $0x4f524f45, 0xb8000    /* ER */
    movl $0x4f3a5252, 0xb8004    /* R: */
    movl $0x4f4e5f4e, 0xb8008    /* N_ */
    movl $0x4f4d5f4f, 0xb800c    /* O_ */
    movl $0x4f545f42, 0xb8010    /* T_ */
    hlt

.code64
_start64:
    /* Set up 64-bit segment registers */
    mov $0x10, %ax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %fs
    mov %ax, %gs
    mov %ax, %ss

    /* Setup 64-bit stack */
    mov $stack_top, %rsp

    /* Enable SSE (floating point and vector registers) */
    mov %cr0, %rax
    and $0xFFFFFFFFFFFFFFFB, %rax    /* Clear CR0.EM (bit 2) */
    or $0x2, %rax                   /* Set CR0.MP (bit 1) */
    mov %rax, %cr0
    mov %cr4, %rax
    or $0x600, %rax                 /* Set CR4.OSFXSR (bit 9) and CR4.OSXMMEXCPT (bit 10) */
    
    /* Enable AVX (CR4.OSXSAVE and XCR0 AVX/SSE bits) */
    or $0x40000, %rax               /* Set CR4.OSXSAVE (bit 18) */
    mov %rax, %cr4

    xor %ecx, %ecx                  /* XCR0 index is 0 */
    .byte 0x0f, 0x01, 0xd0          /* xgetbv instruction */
    or $0x7, %eax                   /* Set x87 (bit 0), SSE (bit 1), AVX (bit 2) */
    .byte 0x0f, 0x01, 0xd1          /* xsetbv instruction */

    /* Call the Rust kernel main */
    /* Arguments:
       rdi = multiboot magic (was eax/edi)
       rsi = multiboot info pointer (was ebx/esi)
    */
    call kernel_main

    /* Loop forever if kernel_main returns */
.loop:
    hlt
    jmp .loop

/* Common Interrupt Handler */
common_interrupt_handler:
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rax
    pushq %rcx
    pushq %rdx
    pushq %rbx
    pushq %rbp
    pushq %rsi
    pushq %rdi

    /* Align stack for C/Rust ABI and pass pointer to the frame */
    movq %rsp, %rdi
    call handle_interrupt

    popq %rdi
    popq %rsi
    popq %rbp
    popq %rbx
    popq %rdx
    popq %rcx
    popq %rax
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    popq %r12
    popq %r13
    popq %r14
    popq %r15

    /* Remove int_num and error_code */
    addq $16, %rsp
    iretq

/* switch_context(prev_rsp: *mut usize, next_rsp: usize) */
switch_context:
    pushq %rbp
    pushq %rbx
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15

    movq %rsp, (%rdi)     /* Save current RSP to *prev_rsp */
    movq %rsi, %rsp       /* Load next RSP */

    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbx
    popq %rbp
    retq

/* Helper macros for generating interrupt stubs */
.macro no_error_code_stub num
.global interrupt_stub_\num
interrupt_stub_\num:
    pushq $0
    pushq $\num
    jmp common_interrupt_handler
.endm

.macro error_code_stub num
.global interrupt_stub_\num
interrupt_stub_\num:
    pushq $\num
    jmp common_interrupt_handler
.endm

/* Define interrupt stubs */
no_error_code_stub 0
no_error_code_stub 1
no_error_code_stub 2
no_error_code_stub 3
no_error_code_stub 4
no_error_code_stub 5
no_error_code_stub 6
no_error_code_stub 7
error_code_stub 8
no_error_code_stub 9
error_code_stub 10
error_code_stub 11
error_code_stub 12
error_code_stub 13
error_code_stub 14
no_error_code_stub 15
no_error_code_stub 16
error_code_stub 17
no_error_code_stub 18
no_error_code_stub 19
no_error_code_stub 20
no_error_code_stub 21
no_error_code_stub 22
no_error_code_stub 23
no_error_code_stub 24
no_error_code_stub 25
no_error_code_stub 26
no_error_code_stub 27
no_error_code_stub 28
no_error_code_stub 29
no_error_code_stub 30
no_error_code_stub 31

/* IRQ stubs */
no_error_code_stub 32 /* Timer */
no_error_code_stub 33 /* Keyboard */
no_error_code_stub 128 /* Syscall 0x80 */

.global syscall_entry
syscall_entry:
    # Save user RSP
    movq %rsp, KERNEL_STACK_TEMP(%rip)
    # Switch to kernel stack
    movq CURRENT_KERNEL_STACK(%rip), %rsp

    # Construct InterruptStackFrame
    pushq $0x1B # ss
    pushq KERNEL_STACK_TEMP(%rip) # user rsp
    pushq %r11  # rflags
    pushq $0x23 # cs
    pushq %rcx  # rip
    
    pushq $0 # error_code
    pushq $0 # int_num
    
    # Save general purpose registers
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rax
    pushq %rcx
    pushq %rdx
    pushq %rbx
    pushq %rbp
    pushq %rsi
    pushq %rdi

    # Call Rust handler
    movq %rsp, %rdi
    call handle_linux_syscall

    # Restore registers
    popq %rdi
    popq %rsi
    popq %rbp
    popq %rbx
    popq %rdx
    popq %rcx
    popq %rax
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    popq %r12
    popq %r13
    popq %r14
    popq %r15

    # Skip int_num and error_code
    addq $16, %rsp

    # Pop user RIP into rcx, skip CS, pop user RFLAGS into r11, pop user RSP
    popq %rcx
    addq $8, %rsp
    popq %r11
    popq %rsp

    sysretq

.section .data
.align 4096
p4_table:
    .quad p3_table + 0x3 /* present, writable */
    .zero 4088
p3_table:
    .quad p2_table + 0x3 /* present, writable */
    .zero 4088
p2_table:
    /* Map 512 entries, each 2MB, mapping the first 1GB identity */
    .set i, 0
    .rept 512
    .quad (i * 2 * 1024 * 1024) + 0x83 /* present, writable, huge page (0x80) */
    .set i, i + 1
    .endr

.align 8
gdt64:
    .quad 0 /* null descriptor */
    /* Code segment descriptor: Executable (bit 43), Descriptor type (bit 44), Present (bit 47), 64-bit long mode (bit 53) */
    .quad (1 << 43) | (1 << 44) | (1 << 47) | (1 << 53)
    /* Data segment descriptor: Writable (bit 41), Descriptor type (bit 44), Present (bit 47) */
    .quad (1 << 41) | (1 << 44) | (1 << 47)
gdt64_pointer:
    .word . - gdt64 - 1
    .quad gdt64

.section .bss
.align 16
stack_bottom:
    .zero 65536 /* 64KB stack */
stack_top:
