# Spark

A monolithic x86_64 kernel written in Rust, booted via multiboot/QEMU,
capable of running a real Alpine Linux (musl + BusyBox) userland to an
interactive shell.

## What it does

- Boots 32-bit protected mode → long mode transition (`boot.S`), jumps into
  a Rust `kmain`.
- GDT/IDT/TSS setup, PIC remapping, PS/2 keyboard driver, VGA text-mode
  console with a minimal ANSI/VT100 escape sequence parser, COM1 serial
  console.
- Physical frame allocator (bitmap-based) + a simple kernel heap allocator.
- Preemptive multitasking: PIT-driven scheduler, per-process page tables,
  `vfork`-based process creation.
- ext4 filesystem driver (read-only) mounted from a raw disk image.
- ELF loader with PT_INTERP support — loads dynamically linked PIE
  binaries and their interpreter (`ld-musl-x86_64.so.1`), including
  auxiliary vector construction.
- A Linux-compatible x86_64 syscall ABI (`syscall`/`sysret`) covering
  enough of the surface (`read`/`write`/`open`/`openat`/`stat`/`fstat`/
  `mmap`/`brk`/`execve`/`fork`/`wait4`/`getdents64`/`ioctl`/`poll`/
  `sysinfo`/...) for a real BusyBox `ash` to run interactively.
- Virtual devices: `/dev/null`, `/dev/zero`, `/dev/console`, `/dev/tty`,
  `/proc/meminfo` (generated live from the physical frame allocator).
- A minimal custom `init` (`userspace/init.c`) that execs `/bin/sh`.

End result: boots to a live `#` prompt running genuine Alpine BusyBox
`ash`, with working keyboard input (including backspace, Ctrl+C/Ctrl+D,
arrow keys), `ls`, `cd`, `vi`, `free`, and other coreutils.

## Known gaps

- No networking (no PCI/virtio driver at all).
- No write support in the ext4 driver (rootfs is effectively read-only).
- Process page tables are never freed on exit — long-running sessions can
  exhaust the physical frame allocator.
- `mmap` doesn't correctly handle multi-segment shared library loading
  (sub-page-aligned offsets, BSS zero-fill), so dynamically loading a
  library beyond the main executable + its interpreter (e.g. `apk`'s
  dependencies) fails with unresolved symbols.

See `AGENTS.md` for the full chronological list of bugs found and fixed.

## Building

Requires: a recent stable Rust toolchain, `gcc`, binutils (`ld`,
`objcopy`), `qemu-system-x86_64`, `e2fsprogs` (`mke2fs`).

```sh
cargo build          # builds the Rust kernel library
make                 # links boot.o + the Rust lib into kernel.elf,
                      # converts to a 32-bit ELF header (kernel32.elf)
                      # for multiboot, and builds disk.img from
                      # alpine_root/ if it doesn't exist yet
```

`alpine_root/` (an extracted Alpine minirootfs with device nodes added)
is required to build `disk.img` and is not part of this repository —
provide your own or extract Alpine's `x86_64` minirootfs tarball there
before running `make`.

## Running

```sh
make run             # QEMU with an SDL display + serial passthrough
make run-serial       # QEMU with no graphical display, serial only
```

## Userspace

`userspace/init.c` is the only custom binary actually in use — it's
compiled as a musl-linked PIE binary (matching the kernel's PT_INTERP/
PIE-load-bias loader) and execs into `/bin/sh`, which is the real,
unmodified Alpine BusyBox `ash`. `userspace/sh.c` and `userspace/hello.c`
are standalone test binaries, not part of the boot path.

## License

MIT for the kernel and `userspace/init.c` (this repository's own code).
The bundled Alpine rootfs, if you build one, is third-party — it keeps
its own upstream licenses (BusyBox is GPLv2, musl is MIT, etc.) and is
not covered by this repository's license.
