#define NULL ((void*)0)

long syscall3(long num, long arg1, long arg2, long arg3) {
    long ret;
    __asm__ volatile(
        "mov %1, %%rax\n\t"
        "mov %2, %%rdi\n\t"
        "mov %3, %%rsi\n\t"
        "mov %4, %%rdx\n\t"
        "syscall\n\t"
        "mov %%rax, %0\n\t"
        : "=r"(ret)
        : "r"(num), "r"(arg1), "r"(arg2), "r"(arg3)
        : "rax", "rdi", "rsi", "rdx", "rcx", "r11", "memory"
    );
    return ret;
}

long sys_write(int fd, const void* buf, unsigned long count) {
    return syscall3(1, fd, (long)buf, count);
}

long sys_vfork() {
    long ret;
    __asm__ volatile(
        "mov $58, %%rax\n\t"
        "syscall\n\t"
        "mov %%rax, %0\n\t"
        : "=r"(ret)
        :
        : "rax", "rcx", "r11", "memory"
    );
    return ret;
}

long sys_execve(const char* filename, char* const argv[], char* const envp[]) {
    return syscall3(59, (long)filename, (long)argv, (long)envp);
}

long sys_wait4(int pid, int* wstatus, int options, void* rusage) {
    long ret;
    __asm__ volatile(
        "mov $61, %%rax\n\t"
        "mov %1, %%rdi\n\t"
        "mov %2, %%rsi\n\t"
        "mov %3, %%rdx\n\t"
        "mov %4, %%r10\n\t"
        "syscall\n\t"
        "mov %%rax, %0\n\t"
        : "=r"(ret)
        : "r"((long)pid), "r"((long)wstatus), "r"((long)options), "r"((long)rusage)
        : "rax", "rdi", "rsi", "rdx", "r10", "rcx", "r11", "memory"
    );
    return ret;
}

void print(const char* s) {
    unsigned long len = 0;
    while (s[len]) len++;
    sys_write(1, s, len);
}

void _start() {
    print("\n------------------------------------------------\n");
    print("Welcome to Init on Toy Monolithic Kernel!\n");
    print("------------------------------------------------\n\n");

    while (1) {
        print("init: starting shell /bin/sh...\n");
        long pid = sys_vfork();
        if (pid == 0) {
            // Child
            char* argv[] = { "/bin/sh", NULL };
            char* envp[] = {
                "TERM=linux",
                "HOME=/root",
                "PATH=/bin:/sbin:/usr/bin:/usr/sbin",
                "PS1=# ",
                NULL
            };
            sys_execve("/bin/sh", argv, envp);
            print("init: failed to execute /bin/sh!\n");
            // sys_exit(1)
            __asm__ volatile("mov $60, %%rax\n\tmov $1, %%rdi\n\tsyscall" : : : "rax", "rdi");
        } else if (pid > 0) {
            // Parent
            int status = 0;
            sys_wait4(pid, &status, 0, NULL);
            print("init: shell exited, respawning in 2 seconds...\n");
            // Simple delay loop
            for (volatile long i = 0; i < 50000000; i++);
        } else {
            print("init: vfork failed!\n");
            for (volatile long i = 0; i < 50000000; i++);
        }
    }
}
