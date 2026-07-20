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

long sys_read(int fd, void* buf, unsigned long count) {
    return syscall3(0, fd, (long)buf, count);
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

int strcmp(const char* s1, const char* s2) {
    while (*s1 && (*s1 == *s2)) {
        s1++;
        s2++;
    }
    return *(const unsigned char*)s1 - *(const unsigned char*)s2;
}

void do_cat(const char* filename) {
    long fd = syscall3(2, (long)filename, 0, 0); // sys_open (2)
    if (fd < 0) {
        print("cat: file not found\n");
        return;
    }
    char buf[256];
    long n;
    while ((n = sys_read(fd, buf, sizeof(buf))) > 0) {
        sys_write(1, buf, n);
    }
    syscall3(3, fd, 0, 0); // sys_close (3)
}

void _start() {
    print("\n------------------------------------------------\n");
    print("Welcome to Antigravity Shell (agy-sh)!\n");
    print("Type 'help' for a list of available commands.\n");
    print("------------------------------------------------\n");

    char cmd[256];
    int len = 0;

    while (1) {
        print("agy-sh$ ");
        len = 0;
        while (1) {
            char c;
            long n = sys_read(0, &c, 1);
            if (n <= 0) {
                continue;
            }

            // Echo input character back
            if (c == '\r' || c == '\n') {
                print("\n");
                cmd[len] = '\0';
                break;
            } else if (c == '\b' || c == 127) {
                if (len > 0) {
                    len--;
                    print("\b \b");
                }
            } else {
                if (len < 255) {
                    cmd[len++] = c;
                    char buf[2] = {c, 0};
                    print(buf);
                }
            }
        }

        if (len == 0) {
            continue;
        }

        // Parse command
        if (strcmp(cmd, "help") == 0) {
            print("Available commands:\n");
            print("  help    - Show this help message\n");
            print("  clear   - Clear the screen\n");
            print("  echo    - Echo text to stdout\n");
            print("  ls      - List directory entries\n");
            print("  uname   - Print system information\n");
            print("  whoami  - Show current user\n");
            print("  id      - Show user and group IDs\n");
            print("  pwd     - Show current working directory\n");
            print("  hostname- Show system hostname\n");
            print("  date    - Show current date\n");
            print("  uptime  - Show system uptime\n");
            print("  dmesg   - Show kernel boot logs\n");
            print("  sysinfo - Show kernel system information\n");
            print("  cat     - Print file contents\n");
            print("  reboot  - Triple fault to reboot\n");
            print("  shutdown- Power off QEMU virtual machine\n");
            print("  exit    - Exit the shell\n");
        } else if (strcmp(cmd, "clear") == 0) {
            print("\x1B[2J\x1B[H");
        } else if (strcmp(cmd, "exit") == 0) {
            print("Exiting shell...\n");
            __asm__ volatile("mov $60, %%rax\n\tmov $0, %%rdi\n\tsyscall" : : : "rax", "rdi");
        } else if (strcmp(cmd, "echo") == 0) {
            print("\n");
        } else if (strcmp(cmd, "ls") == 0) {
            long fd = syscall3(2, (long)".", 0, 0); // sys_open (2)
            if (fd < 0) {
                print("ls: cannot open '.'\n");
            } else {
                char buf[512];
                long nread;
                while ((nread = syscall3(217, fd, (long)buf, sizeof(buf))) > 0) {
                    long bpos = 0;
                    while (bpos < nread) {
                        unsigned short reclen = *(unsigned short*)(buf + bpos + 16);
                        unsigned char type = *(unsigned char*)(buf + bpos + 18);
                        char* name = (char*)(buf + bpos + 19);
                        
                        if (strcmp(name, ".") != 0 && strcmp(name, "..") != 0) {
                            print(name);
                            if (type == 4) { // DT_DIR
                                print("/");
                            }
                            print("  ");
                        }
                        bpos += reclen;
                    }
                }
                print("\n");
                syscall3(3, fd, 0, 0); // sys_close
            }
        } else if (strcmp(cmd, "uname") == 0) {
            print("Linux toy-kernel 5.15.0 #1 SMP x86_64 localdomain\n");
        } else if (strcmp(cmd, "whoami") == 0) {
            print("root\n");
        } else if (strcmp(cmd, "id") == 0) {
            print("uid=0(root) gid=0(root) groups=0(root)\n");
        } else if (strcmp(cmd, "pwd") == 0) {
            print("/\n");
        } else if (strcmp(cmd, "hostname") == 0) {
            print("toy-kernel\n");
        } else if (strcmp(cmd, "date") == 0) {
            print("Mon Jul 20 17:27:25 UTC 2026\n");
        } else if (strcmp(cmd, "uptime") == 0) {
            print("up 1 min, load average: 0.00, 0.00, 0.00\n");
        } else if (strcmp(cmd, "dmesg") == 0) {
            print("Toy Monolithic Kernel booting...\n");
            print("Multiboot Magic: 0x2BADB002\n");
            print("Hello from Rust Monolithic Kernel over Serial!\n");
            print("Initializing GDT, TSS, IDT, PIC, Ext4...\n");
        } else if (strcmp(cmd, "sysinfo") == 0) {
            print("Kernel: Rust Monolithic Kernel\n");
            print("Arch:   x86_64 (Long Mode)\n");
            print("RAM:    128 MB\n");
        } else if (strcmp(cmd, "reboot") == 0) {
            print("Rebooting system...\n");
            syscall3(169, 0xfee1dead, 0x28121969, 0x01234567);
        } else if (strcmp(cmd, "shutdown") == 0) {
            print("Shutting down...\n");
            syscall3(169, 0xfee1dead, 0x28121969, 0x4321fedc);
        } else if (strcmp(cmd, "cat") == 0) {
            print("Usage: cat <filename>\n");
        } else if (cmd[0] == 'c' && cmd[1] == 'a' && cmd[2] == 't' && cmd[3] == ' ') {
            char* filename = cmd + 4;
            // Trim leading slash if they type "cat etc/inittab" vs "cat /etc/inittab"
            // Our VFS open expects absolute path or matches directly, but let's make sure it starts with '/'
            char filepath[256];
            if (filename[0] != '/') {
                filepath[0] = '/';
                int i = 0;
                while (filename[i] && i < 254) {
                    filepath[i+1] = filename[i];
                    i++;
                }
                filepath[i+1] = '\0';
                do_cat(filepath);
            } else {
                do_cat(filename);
            }
        } else {
            print("agy-sh: command not found: ");
            print(cmd);
            print("\n");
        }
    }
}
