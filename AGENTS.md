# Antigravity Pair-Programming Session Summary

File document architecture, achievements, fixed bugs, current status of monolithic toy kernel (**Spark**) in Rust.

## System Architecture

```mermaid
graph TD
    A[QEMU / Multiboot] -->|32-bit Protected Boot| B[boot.S]
    B -->|Setup Page Tables & transition to Long Mode| C[Rust Entry kmain]
    C --> D[Kernel Subsystems]
    D --> D1[VGA & Serial COM1 Drivers]
    D --> D2[Memory Manager: Frame Allocator & Locked Heap]
    D --> D3[GDT / IDT / TSS]
    D --> D4[Multitasking & Scheduler]
    D --> D5[VFS & Ext4 Driver]
    D --> D6[ELF Executable Loader]
    D5 -->|Mount Ext4 Disk Image| E[Disk Device]
    D4 -->|sys_execve /sbin/init| F[Ring 3 User Space]
```

## Accomplishments & Bug Fixes

### 1. Dynamic Linker & Interpreter Support (PT_INTERP)
- **Feature**: Added load support for dynamically linked ELF binaries.
- **Implementation**:
  - ELF loader in `src/elf.rs` scans program headers for `PT_INTERP` (type 3).
  - If present, extract interpreter path (e.g. `/lib/ld-musl-x86_64.so.1`), open it, map segments at base address `0x7fc000000000`, set CPU entry point (`RIP`) to interpreter's entry address.
- **Auxiliary Vector (auxv)**:
  - Implemented stack-based auxiliary vector serialization inside `build_stack_page` in `src/elf.rs`.
  - Passes crucial values needed by dynamic loaders (`ld-musl` and `ld-linux`): `AT_PHDR` (main program headers), `AT_PHENT` (header entry size), `AT_PHNUM` (header count), `AT_BASE` (interpreter base address), `AT_ENTRY` (main program entry point), `AT_PAGESZ` (4096).

### 2. Position-Independent Executable (PIE) Load Bias
- **Problem**: Alpine Linux binaries (`busybox`, `/bin/sh`) compiled as PIE, specify segment addresses starting at `0x0`. Loading direct at `0x0` overwrote/collided w/ kernel's identity-mapped code directories in first 4MB, triggered page faults.
- **Solution**: Implemented load bias offset `0x555555554000` for all ET_DYN (PIE) main executables, loading them safe above kernel space, mapping dynamically.

### 3. Page Table Walker Huge Page Resolution (CR2 Panic Fix)
- **Problem**: Loading Alpine's PIE binaries, `get_page_phys_addr` in `src/elf.rs` triggered null pointer dereference walking boot table. Assumed all table entries point to another 4KB page table, but first 1GB of kernel memory identity-mapped using 2MB huge pages (`0x80` bit set).
- **Solution**: Refactored `get_page_phys_addr` to check bit 7 (`0x80`) in both PDPT and PDT levels, properly translate virtual addresses for huge pages w/o traversing nonexistent lower levels.

### 4. Custom Minimal Userland Init (historical entry - superseded)
- **Feature**: Attempted to replace GPL-licensed BusyBox w/ minimal C-based userland.
- **Implementation**: Written and compiled statically-linked, 64-bit binaries `/sbin/init`, `/bin/sh`.
- **Correction**: This entry originally described these as "BSD-licensed" - that framing was inaccurate/aspirational and has been dropped project-wide (see project license note below). Only `/sbin/init` (`userspace/init.c`) ended up being the real custom binary in use; `/bin/sh` is the real Alpine BusyBox (see fix #14 note below).
- **Shell Commands**: Refactored `ls` to dynamically query directory contents via `sys_getdents64`, `cat` to parse and output files dynamically.

### 5. Unix "Everything is a File" Device Mapping
- **Feature**: Implemented virtual devices in VFS (`src/vfs.rs`):
  - `/dev/null`: returns EOF (0 bytes) on read, acts as sink on write.
  - `/dev/zero`: returns infinite null bytes on read, acts as sink on write.
  - `/dev/console` / `/dev/tty`: routes to COM1 serial port and PS/2 keyboard ring buffers.

### 6. Dynamic Directory Reading (`sys_getdents64`)
- **Feature**: Implemented Linux system call `217` (`sys_getdents64`) to dynamically read directory entries from Ext4 driver, format into 8-byte aligned `linux_dirent64` structs, copy to userspace.

### 7. PS/2 Keyboard Input and Blinking Hardware Cursor
- **Input**: remap IRQ1 keyboard interrupt, read scancodes from PS/2 port `0x60`, translate US-QWERTY layout, buffer characters in shared input queue.
- **VGA Cursor**: integrated VGA CRT controller registers, program indices `0x0E`/`0x0F` (ports `0x3D4`/`0x3D5`), render blinking hardware cursor tracking console prompt.

### 8. Terminals & Process Groups (SIGTTIN Loop Fix)
- **Feature**: Implemented `TIOCSCTTY` ioctl (`0x540E`) to set `FOREGROUND_PGID` to calling process's PGID.
- **Fix**: Corrected `sys_getpgid` to return actual process group ID (`pgid`) not PID. Resolved loop where `/bin/sh` constantly sent itself `SIGTTIN` thinking it was in background.

### 9. Empty Environment NULL Deref Fix (`/bin/sh` TIOCGWINSZ Crash)
- **Problem**: Alpine `/bin/sh` (musl/BusyBox ash) crashed w/ Page Fault right after `ioctl(0, TIOCGWINSZ)`, during line-editor terminal-capability setup.
- **Root Cause**: `userspace/init.c` execve'd `/bin/sh` w/ empty `envp[] = { NULL }` — no `TERM` set. Ash's line editor unconditionally indexes into a terminfo/capability lookup keyed by `getenv("TERM")`, null-derefs when missing. Kernel's `TIOCGWINSZ` ioctl handler (`src/syscall.rs`) was already correct, not the culprit.
- **Fix**: `userspace/init.c` now passes `TERM=linux`, `HOME=/root`, `PATH=/bin:/sbin:/usr/bin:/usr/sbin`, `PS1=# ` in envp.
- **Build note**: `init` binary must stay a musl-linked PIE (`ld-musl-x86_64.so.1` interpreter) to match the kernel's PT_INTERP/PIE-load-bias loader — build w/ the musl cross toolchain at `~/projects/spark/toolchain/x86_64-linux-musl-cross/bin/x86_64-linux-musl-gcc -nostartfiles` (needed since `init.c` hand-rolls its own `_start`, no libc startup). Do **not** use system glibc `-static`; produces incompatible ABI/format, kernel will page-fault immediately at entry.

### 10. User Stack Growth (On-Demand Paging) + Page Fault Handler Double-Fault Fix
- **Problem**: After fix #9, `/bin/sh` progressed further but Page Faulted again at `CR2 == RSP`, then a second Page Fault occurred in kernel mode (`CS=0x8`) at the same address, escalating toward kernel-stack exhaustion / double fault.
- **Root Cause (stack growth)**: ELF loader (`src/elf.rs`) maps a fixed 8-page (32KB) user stack at `[0x7FFFE000, 0x80000000)` w/ no guard page or growth mechanism. `/bin/sh`'s line editor needs more than 32KB.
- **Root Cause (handler double-fault)**: `handle_interrupt`'s CPU-exception debug path (`src/idt.rs`) unconditionally dereferenced `RSP` region for a stack-trace dump w/o checking the pages were actually mapped — deref'd the very same unmapped address that caused the original fault, triggering a second #PF inside the handler itself (in kernel mode), which recursed until the 64KB per-process kernel stack was exhausted.
- **Fix**:
  - `src/idt.rs`: page fault (`int_num == 14`) handler now detects user-mode faults w/ `CR2` in `[0x7FE00000, 0x80000000)` that aren't yet mapped, and demand-maps a new zeroed page via `elf::get_page_phys_addr` / `memory::allocate_page` / `memory::map_page_in_table`, then returns (CPU retries the faulting instruction via `iret`) instead of panicking. Caps growth at 2MB total.
  - `src/idt.rs`: stack-trace dump in the panic path now checks `get_page_phys_addr` before dereferencing, preventing the recursive-fault-in-handler bug regardless of cause.
  - `src/elf.rs`: `get_page_phys_addr` made `pub(crate)` so `idt.rs` can reuse it.
  - Note: `Tss.ist` (`src/gdt.rs`) is still never populated — no dedicated IST stack for `#DF`/`#PF`. Still a latent risk if a *different* unhandled kernel-mode fault occurs; not fixed here, out of scope for this pass.

### 11. Removed Per-Syscall Debug Logging
- **Change**: `handle_linux_syscall` (`src/syscall.rs`) no longer prints `SYSCALL [PID ...]: ...` to serial for every syscall. Was flooding the console, obscuring real output. Debug printfs elsewhere (ELF load trace, execve trace, page table dumps) left as-is.

### 12. Cursor-Position-Report (`ESC[6n`) Auto-Response
- **Problem**: `/bin/sh` prompt wrote `# ` then `ESC[6n` (ANSI cursor-position-report query) and blocked reading stdin for a response no real terminal emulator was providing.
- **Fix**: `File::write` for `FileType::Tty` (`src/vfs.rs`) now detects `\x1b[6n` in the written bytes and immediately injects a fake `\x1b[1;1R` response into the keyboard input ring buffer (`push_input_char`), unblocking the reader without needing a real VT100 emulator.

### 13. Keyboard Input Deadlock (IF Cleared on Syscall Entry, Never Restored)
- **Problem**: Even after fix #12, keyboard input never reached the shell — typing produced zero effect, no `IRQ1`/`IRQ0` activity at all while a process was blocked in a `read()`/`poll()` syscall on stdin.
- **Root Cause**: All IDT gates (`IdtEntry::set_handler`, `src/idt.rs`) are configured as **Interrupt Gates** (type `0x0E`), which cause the CPU to automatically clear `RFLAGS.IF` on entry. `common_interrupt_handler` (`boot.S`) never executes `sti` before returning via `iretq` (which restores the *original* pre-interrupt `RFLAGS` from the stack, not live `EFLAGS`). Net effect: **the entire body of every syscall handler runs with hardware interrupts globally disabled**, including any blocking busy-wait loop. Two separate busy-wait loops hit this:
  - `File::read` for `FileType::Tty` (`src/vfs.rs`) — used by `sys_read` (fd 0).
  - `sys_poll` (`src/syscall.rs`) — used by ash's line editor for the actual `read()`/`poll()`-based input wait (this is the one that was actually stuck in practice, past the CPR fix in #12).
  Both loops waited for `PS/2` keyboard IRQ1 to populate the input ring buffer, but IRQ1 could never fire while inside the syscall handler with `IF=0` — permanent deadlock. `sys_poll` additionally ignored its `timeout` parameter entirely (blocked forever on any `timeout > 0`, only honoring `timeout == 0`).
- **Fix**: Added `asm!("sti")` at the start of both busy-wait loops (safe — `iretq` restores the correct flags from the original interrupt frame regardless of live `EFLAGS` set mid-handler, so nothing needs to `cli` afterward). Also made `sys_poll` respect its `timeout` argument properly, using `idt::TIMER_TICKS` (100Hz PIT) to bound the wait instead of blocking indefinitely.
- **Verified**: Boot to `#` prompt, live keyboard input via SDL window and via QEMU monitor `sendkey`, ran `help` (printed builtin list), `busybox`, launched `vi` (full ANSI/VT100 cursor-positioned editor UI rendered correctly), confirmed working end-to-end with a real user typing live into the SDL window.
- **Broader implication**: any *other* future blocking syscall implemented as a busy-wait loop inside a syscall handler will hit the same deadlock unless it also `sti`s first. Worth considering a fix at the `common_interrupt_handler` level (`boot.S`) — e.g. `sti` right after saving state for all non-critical vectors — instead of patching each busy-wait site individually.

### 14. Backspace Key Sent Wrong Byte (BS vs DEL Mismatch)
- **Problem**: Backspace key on the PS/2 keyboard didn't erase characters correctly in `ash`'s line editor.
- **Root Cause**: `SCANCODE_MAP`/`SCANCODE_MAP_SHIFT` (`src/idt.rs`) mapped the Backspace scancode (`0x0E`) to `'\x08'` (BS), but our own fake termios (`TCGETS`, `src/syscall.rs`) reports `VERASE = 127` (DEL), and `TERM=linux` (set in `userspace/init.c`, fix #9) conventionally expects DEL (`^?`, `0x7F`) for backspace, not BS — standard Linux console behavior.
- **Fix**: Both scancode tables now map `0x0E` → `'\x7f'` instead of `'\x08'`, matching `VERASE` and the `linux` terminfo convention.
- **Known gap**: Extended-scancode keys (arrow keys, Delete, Home/End — anything sent with an `0xE0` prefix byte) aren't handled at all. The `0xE0` prefix byte itself is silently dropped (`scancode < 128` filters it out, since `0xE0 = 224`), and the follow-up scancode byte gets looked up in the normal (non-extended) table, where it's currently unmapped (`'\0'`) for all the extended keys tested so far — so arrow keys are a harmless no-op today, not garbage input, but also don't provide shell history navigation etc. No Ctrl-key modifier tracking either (no `Ctrl+C`/SIGINT from keyboard). Out of scope for this pass; flagging for whoever wants full line-editing/job-control support.

---

## Current Status & Next Steps

1. **Alpine Rootfs Integration**: Downloaded official Alpine Linux x86_64 stage3 rootfs, replaced symlinks w/ copies of `busybox`, created device node placeholders in `/dev/`, formatted 64MB Ext4 disk image (`disk.img`) using `mke2fs -d alpine_root`.
2. **Alpine Boot Trajectory**: Spark kernel boots ok, loads Alpine's `/sbin/init` PIE binary, executes musl dynamic linker, maps all segments, parses `/etc/inittab`, spawns first echo process, forks `/bin/sh` ok.
3. **Current Status**: **Fully interactive Alpine `/bin/sh` confirmed working end-to-end** — boots to `#` prompt, accepts live keyboard input (verified via SDL window + QEMU monitor `sendkey`), runs built-in commands (`help`, `cd`, etc.), executes external binaries (`busybox`), and launches full-screen terminal apps (`vi`, with correct ANSI/VT100 cursor rendering). Fixes #9–#14 above resolved the full chain: empty envp → stack growth/page-fault-handler double-fault → `ESC[6n` CPR hang → keyboard/poll deadlock from IF-cleared-on-syscall-entry → backspace BS/DEL mismatch.
   - **Note on "Alpine"**: `/bin/sh` is a literal byte-identical copy of `/bin/busybox` (same md5) — real BusyBox `ash`, not the "custom BSD-licensed sh" described in fix #4 (that doc entry is stale/aspirational for `sh`; only `/sbin/init` actually matches the custom `userspace/init.c` build today). So: genuine Alpine BusyBox userland, running under a custom minimal init (not OpenRC/systemd) — no OpenRC service logs are expected, that's by design.
4. **Next Actions for Next Agent**:
   - Handle extended (`0xE0`-prefixed) PS/2 scancodes for arrow keys / Delete / Home / End (see fix #14 known gap) — needed for shell history navigation and proper `vi` cursor movement via arrow keys.
   - Add Ctrl-key modifier tracking for `Ctrl+C` (SIGINT) / `Ctrl+D` (EOF) job-control support.
   - Populate `Tss.ist` (`src/gdt.rs`) w/ a dedicated IST stack for `#DF` (vector 8) and `#PF` (vector 14), so a genuine unrelated kernel-mode fault doesn't cascade into a triple fault w/ no diagnostic output.
   - Consider moving `sti` into `common_interrupt_handler` (`boot.S`) globally instead of per-busy-wait-site (see #13) to prevent the same deadlock class from recurring in future blocking syscalls.
   - Implement `rt_sigreturn` and signal stack contexts if signal handling becomes necessary.
   - Support major virtual devices in VFS: `/dev/urandom` (PRNG), `/dev/ptmx` (PTY master), `/dev/kmsg` (kernel logging).
   - Enable write support in Ext4/VFS to make `/home` and other filesystem paths fully writable.
   - Real terminal emulation is still fake/minimal (`ESC[6n` auto-answered w/ a hardcoded `1;1`, no true VT100 state tracking) — fine for `vi`/`ash` so far since they mostly render blind, but anything that actually reads back cursor state for logic (not just rendering) will get wrong answers.