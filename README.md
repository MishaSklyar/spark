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
- ext4 filesystem driver mounted from a raw disk image, with a Hurd-style
  userspace write translator (`userspace/ext2_translator.c`) - see
  "Filesystem write support" below for exactly what's real vs. still a gap.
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

## Filesystem write support

Real write support exists, but it's narrower than "the rootfs is
writable" — be precise about what's verified:

- **Architecture**: a userspace translator process
  (`userspace/ext2_translator.c`), not kernel-linked code. The kernel only
  provides a synchronous request/reply IPC rendezvous (`src/fs_ipc.rs`,
  syscalls 500-503) and raw disk sector access gated to the translator.
  Modeled on GNU Hurd's translator concept, not on porting a monolithic
  kernel's (Linux/FreeBSD) VFS internals into Spark - see
  `AGENTS.md`/commit history for why that path was abandoned. Disk-format
  struct layouts (superblock, inode, dirent, group descriptor) are
  vendored verbatim from FreeBSD's `sys/fs/ext2fs/` - see
  "Third-party code" below.
- **Verified working, including real growth/creation**:
  - Overwriting bytes within a file's existing allocated blocks
    (`echo XXXXXXXXXX > /etc/hostname`, same length as the original).
  - Creating a brand new file (`echo foo > /root/newfile.txt` on a path
    that didn't exist) - real inode allocation (`alloc_inode`, block-group
    inode bitmap), directory entry insertion (`insert_dir_entry`, splits
    slack in an existing directory record or grows the directory by a
    block if none has room), `FS_OP_CREATE` in the wire protocol.
  - Growing a file past its current size - real block allocation
    (`alloc_block`, block-group block bitmap) + extent-tree append
    (`inode_append_block`, inline extents only - see its comment for the
    ~4-extent fragmentation-limit caveat).
  - `O_TRUNC` (`FS_OP_TRUNCATE`) and `lseek` (previously entirely
    unimplemented - `ENOSYS`'d and crashed ash's redirect-creation path
    the first time file creation actually started working).
  - All of the above survives a full reboot into a fresh QEMU instance
    (`disk.img` re-mounted from scratch, not cached).
  - Symlink resolution (`ls` -> `busybox`) during path lookup.
  - Superblock/group-descriptor free-count bookkeeping is kept correct on
    every allocation (`write_superblock`), so `e2fsck` run against
    `disk.img` afterward should see a consistent filesystem, not just
    "the file happens to be there."
- **Known gaps in the write path**:
  - No `mkdir`/`rmdir`/`rm`/`unlink` (no delete or directory-creation op
    in the wire protocol yet - only file creation and growth).
  - Extent tree growth is inline-only (~4 extents per inode, no spill to
    an indirect/index block) - heavily fragmented write patterns can hit
    `-ENOSPC` with real free space still on disk. Sequential/append-style
    writes (the common case) stay well under this.
  - `O_TRUNC` doesn't free the truncated-away blocks back to the bitmap -
    they're orphaned (unreachable, wasted space) rather than leaked-and-
    reused. Known, flagged in code, not yet fixed.
  - Slow symlinks (target ≥ 60 bytes) aren't resolved - not hit by
    Alpine's short `/bin`, `/lib/ld-musl-*` symlinks in practice.
  - `readv` (used by `od`, some other coreutils) isn't implemented.

## Known gaps

- No networking (no PCI/virtio driver at all).
- No `mkdir`/`rm`/directory deletion, no indirect extent-tree growth, no
  block reclamation on truncate (see "Filesystem write support" above for
  the full breakdown - file creation and growth do work now).
- Process page tables are never freed on exit — long-running sessions can
  exhaust the physical frame allocator.
- No PCI driver / no `virtio-net` — no networking at all yet. This is the
  current front-line task (see `AGENTS.md` fix #16 status / next steps).
  `apk` itself now loads and runs correctly (a previous `fstat` dev/ino
  dedup bug that broke shared-library loading is fixed), but without a
  network driver it can only ever see its local `APKINDEX` cache, not
  actually fetch packages.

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
make run                    # QEMU with an SDL display + serial passthrough
make run-serial              # QEMU with no graphical display, serial only
make run-verbose              # same as run, plus verbose kernel/ELF-loader/
                              # syscall tracing (pass "verbose" via multiboot
                              # cmdline - see serial::is_verbose)
make run-serial-verbose        # same as run-serial, plus verbose tracing
```

## Userspace

`userspace/init.c` is the only custom binary actually in use — it's
compiled as a musl-linked PIE binary (matching the kernel's PT_INTERP/
PIE-load-bias loader) and execs into `/bin/sh`, which is the real,
unmodified Alpine BusyBox `ash`. `userspace/sh.c` and `userspace/hello.c`
are standalone test binaries, not part of the boot path.

## Third-party code

`vendor/freebsd-ext2fs/` contains files taken verbatim from the
[FreeBSD source tree](https://github.com/freebsd/freebsd-src) (`sys/fs/ext2fs/`
and `sys/tools/vnode_if.awk`/`sys/kern/vnode_if.src`), used as the
reference on-disk ext2/3/4 format definitions (superblock, inode,
directory entry, group descriptor structs) for the in-progress userspace
filesystem write-translator. Original authorship: The FreeBSD Project /
The Regents of the University of California, University of Utah CS Dept.
(Lites port), and Aditya Sarawgi. Licensed BSD-2-Clause / BSD-3-Clause —
see the SPDX headers in each vendored file. Not modified except where a
file is explicitly noted as pruned (`vnode_if.src`, trimmed to the VOPs
actually used, upstream blocks otherwise kept verbatim).

`vendor/freebsd-virtio/` contains files taken verbatim from the
[FreeBSD source tree](https://github.com/freebsd/freebsd-src)
(`sys/dev/virtio/`), vendored as reference material for the upcoming
PCI/virtio-net driver work: `network/if_vtnet.c`, `network/if_vtnetvar.h`,
`network/virtio_net.h`, `pci/virtio_pci.c`, `pci/virtio_pci_legacy.c`,
`include/virtio_pci.h`, `include/virtio.h`, `include/virtqueue.h`,
`include/virtio_ring.h`. Original authorship: Bryan Venteicher and The
FreeBSD Project. Licensed BSD-2-Clause / BSD-3-Clause — see the SPDX
headers in each vendored file. Not modified.

## License

BSD-2-Clause for the kernel and `userspace/init.c` (this repository's own
code) — matches the license of the vendored FreeBSD ext2fs material below.
The bundled Alpine rootfs, if you build one, is third-party — it keeps
its own upstream licenses (BusyBox is GPLv2, musl is MIT, etc.) and is
not covered by this repository's license. See "Third-party code" above
for the vendored FreeBSD ext2fs material.
