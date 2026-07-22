KERNEL_ELF = kernel.elf
KERNEL32_ELF = kernel32.elf
BOOT_OBJ = boot.o
RUST_LIB = target/x86_64-unknown-linux-gnu/debug/libkernel.a
DISK_IMG = disk.img

.PHONY: all clean run

all: $(KERNEL32_ELF) $(DISK_IMG)

$(BOOT_OBJ): boot.S
	gcc -c boot.S -o $(BOOT_OBJ) -m64

$(RUST_LIB): src/lib.rs src/serial.rs src/mem.rs src/gdt.rs src/idt.rs src/pic.rs src/syscall.rs src/memory.rs src/process.rs src/ide.rs src/ext4.rs src/vfs.rs src/elf.rs Cargo.toml .cargo/config.toml
	cargo build --target x86_64-unknown-linux-gnu

$(KERNEL_ELF): $(BOOT_OBJ) $(RUST_LIB) linker.ld
	ld -n -T linker.ld -o $(KERNEL_ELF) $(BOOT_OBJ) $(RUST_LIB)

$(KERNEL32_ELF): $(KERNEL_ELF)
	objcopy -I elf64-x86-64 -O elf32-i386 $(KERNEL_ELF) $(KERNEL32_ELF)

$(DISK_IMG):
	dd if=/dev/zero of=$(DISK_IMG) bs=1M count=64
	mke2fs -t ext4 -d alpine_root -F $(DISK_IMG) 64M

NET_ARGS = -netdev user,id=net0 -device virtio-net-pci,netdev=net0,disable-legacy=off,disable-modern=on

# KVM hardware acceleration (host is x86_64 w/ /dev/kvm) instead of the
# default TCG software JIT - TCG's translation-block cache adds ~40MB of
# host RSS overhead on top of the guest's own 128MB regardless of guest
# activity, which is most of "why does the kernel use so much RAM" in
# the host-side qemu-system-x86_64 process. KVM_ARGS is split out so it
# can be dropped (e.g. `make run KVM_ARGS=` on a host without /dev/kvm).
KVM_ARGS = -enable-kvm -cpu host

run: $(KERNEL32_ELF) $(DISK_IMG)
	LD_LIBRARY_PATH=lib qemu-system-x86_64 $(KVM_ARGS) -kernel $(KERNEL32_ELF) -drive file=$(DISK_IMG),format=raw,media=disk $(NET_ARGS) -display sdl -serial stdio

run-serial: $(KERNEL32_ELF) $(DISK_IMG)
	LD_LIBRARY_PATH=lib qemu-system-x86_64 $(KVM_ARGS) -kernel $(KERNEL32_ELF) -drive file=$(DISK_IMG),format=raw,media=disk $(NET_ARGS) -nographic

run-verbose: $(KERNEL32_ELF) $(DISK_IMG)
	LD_LIBRARY_PATH=lib qemu-system-x86_64 $(KVM_ARGS) -kernel $(KERNEL32_ELF) -append "verbose" -drive file=$(DISK_IMG),format=raw,media=disk $(NET_ARGS) -display sdl -serial stdio

run-serial-verbose: $(KERNEL32_ELF) $(DISK_IMG)
	LD_LIBRARY_PATH=lib qemu-system-x86_64 $(KVM_ARGS) -kernel $(KERNEL32_ELF) -append "verbose" -drive file=$(DISK_IMG),format=raw,media=disk $(NET_ARGS) -nographic

clean:
	cargo clean
	rm -f $(BOOT_OBJ) $(KERNEL_ELF) $(KERNEL32_ELF) $(DISK_IMG) userspace/init userspace/sh userspace/hello
