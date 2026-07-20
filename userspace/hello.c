// hello.c
void print(const char* str) {
    long len = 0;
    while (str[len]) len++;
    __asm__ volatile(
        "mov $4, %%rax\n\t"
        "mov $1, %%rbx\n\t"
        "mov %0, %%rcx\n\t"
        "mov %1, %%rdx\n\t"
        "int $0x80\n\t"
        :
        : "r"(str), "r"(len)
        : "rax", "rbx", "rcx", "rdx"
    );
}

void _start() {
    print("Hello from /bin/hello! Execve works perfectly!\n");
    
    // sys_exit (1): rax=1, rbx=0
    __asm__ volatile(
        "mov $1, %rax\n\t"
        "mov $0, %rbx\n\t"
        "int $0x80\n\t"
    );
    while (1) {}
}
