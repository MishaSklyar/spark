// Wiki pages content database with proper capitalization and classic HTML elements
const wikiPages = {
    about: {
        title: "About Spark",
        subtitle: "An independent monolithic x86_64 kernel built in Rust",
        content: `
            <p>Spark is an independent monolithic kernel developed from scratch in Rust for the x86_64 architecture. It implements the 64-bit Linux system call interface (ABI), enabling it to run unmodified Linux userland applications directly on bare metal.</p>
            
            <div class="highlight-box">
                <p><strong>Key Goal:</strong> To build a modern, high-performance, safe kernel in Rust that respects the UNIX "everything is a file" philosophy and provides dynamic binary compatibility with lightweight Linux-compatible systems.</p>
            </div>

            <h3>Core Philosophies</h3>
            <p><strong>Safety:</strong> By writing the kernel in Rust, we mitigate a massive class of memory safety bugs (such as buffer overflows and dangling pointers) that plague traditional monolithic kernels written in C/C++.</p>
            <p><strong>Everything is a File:</strong> The Virtual Filesystem (VFS) abstracts files, directories, and devices (like <code>/dev/null</code>, <code>/dev/zero</code>, and consoles) under a unified descriptor model.</p>
            <p><strong>Compatibility:</strong> Spark implements native Linux syscall translation instead of virtualization. This means Linux binaries run at native speeds directly on the metal.</p>
        `
    },
    architecture: {
        title: "System Architecture",
        subtitle: "How Spark boots and manages subsystems",
        content: `
            <p>Spark transitions from assembly boot code into a high-level Rust environment, managing scheduling, memory paging, and hardware devices natively.</p>

            <table class="arch-table">
                <thead>
                    <tr>
                        <th>Subsystem</th>
                        <th>Functionality</th>
                        <th>Details</th>
                    </tr>
                </thead>
                <tbody>
                    <tr>
                        <td><b>boot.S</b></td>
                        <td>Initial boot entry</td>
                        <td>Handles Multiboot headers, configures identity paging, and transitions to 64-bit Long Mode.</td>
                    </tr>
                    <tr>
                        <td><b>kmain</b></td>
                        <td>Rust entry point</td>
                        <td>Initializes GDT, IDT, PIC, VFS, Memory Management, and launches the scheduler.</td>
                    </tr>
                    <tr>
                        <td><b>VFS & Ext4</b></td>
                        <td>File and storage layer</td>
                        <td>Mounts the root Ext4 drive partition and exposes virtual devices (devfs).</td>
                    </tr>
                    <tr>
                        <td><b>ELF Loader</b></td>
                        <td>Process execution</td>
                        <td>Loads ELF binaries, checks PT_INTERP, and maps libraries into memory.</td>
                    </tr>
                </tbody>
            </table>

            <h3>Paging and Memory Management</h3>
            <p>Spark manages a physical frame allocator and a global heap allocator. The identity map covers the first 1GB using 2MB huge pages, which allows rapid kernel execution. Process mapping utilizes standard 4KB pages with individual PML4 tables to ensure strict memory isolation between Ring 3 and Ring 0.</p>

            <h3>Scheduling & Multitasking</h3>
            <p>Multitasking uses a round-robin scheduler. It tracks processes via their page directories (PML4), registers states, file descriptors, and process group tracking (PGID) to support job control.</p>
        `
    },
    achievements: {
        title: "Achievements & Features",
        subtitle: "Recent milestones in Spark kernel development",
        content: `
            <p>The development of Spark has achieved several massive milestones to enable standard Linux compatibility:</p>

            <h3>Dynamic Linker Support (PT_INTERP)</h3>
            <p>Spark supports loading dynamically linked binaries. When a dynamically linked program is executed, the kernel detects the <code>PT_INTERP</code> segment, loads the dynamic interpreter (such as a standard C library linker) at base <code>0x7fc000000000</code>, and populates the stack with the Linux Auxiliary Vector (auxv) (including <code>AT_PHDR</code>, <code>AT_ENTRY</code>, <code>AT_BASE</code>).</p>

            <h3>PIE & Dynamic Load Bias</h3>
            <p>Implemented Position-Independent Executable (PIE) support by dynamically shifting binary segment mappings to <code>0x555555554000</code>, resolving page collisions with kernel identity mappings under 4MB.</p>

            <h3>UNIX \"Everything is a File\"</h3>
            <p>Fully integrated virtual device files:
                <ul>
                    <li><code>/dev/null</code>: Discards writes and returns EOF on read.</li>
                    <li><code>/dev/zero</code>: Returns infinite null bytes on read and discards writes.</li>
                    <li><code>/dev/console</code> / <code>/dev/tty</code>: Routes to COM1 serial port and PS/2 keyboard ring buffers.</li>
                </ul>
            </p>

            <h3>Directory Listings (sys_getdents64)</h3>
            <p>Implemented Linux system call 217 (<code>sys_getdents64</code>), allowing standard user programs to dynamically list files from Ext4 directories. Userspace utilities can now scan directory trees natively.</p>
        `
    },
    quickstart: {
        title: "Quickstart Guide",
        subtitle: "Building and running Spark",
        content: `
            <p>You can compile Spark using a standard Rust toolchain and test it in QEMU headless or graphic modes.</p>

            <h3>Prerequisites</h3>
            <p>Make sure you have the following packages installed on your host system:
                <code>gcc, make, qemu-system-x86-64, e2fsprogs, rustup</code>
            </p>

            <h3>Compilation & Run Commands</h3>
            <p>Use the provided Makefile targets to orchestrate building the kernel and the disk image:</p>
            
            <pre># Clean previous builds
make clean

# Build kernel and format disk image
make

# Run headless in the terminal (recommended)
make run-serial

# Run with QEMU graphic display (SDL window with blinking cursor)
make run</pre>

            <h3>Running Userland Rootfs</h3>
            <p>The build downloads a lightweight Linux-compatible Stage3 rootfs, extracts it, configures the init system, and packs the directories directly into the 64MB Ext4 disk image using <code>mke2fs -d</code>. The Spark kernel boots this image, maps the dynamic loader, and drops into an interactive shell!</p>
        `
    },
    roadmap: {
        title: "Roadmap & Future Work",
        subtitle: "What lies ahead for Spark",
        content: `
            <p>Our next development targets aim to expand system call coverage to achieve complete usability for development toolchains:</p>

            <h3>1. Full Signal Delivery (rt_sigreturn)</h3>
            <p>Implement signal contexts, signal stacks, and the <code>rt_sigreturn</code> syscall so that user shells can handle job control signals (like Ctrl+C / SIGINT) and child termination notifications (SIGCHLD) correctly.</p>

            <h3>2. Networking Subsystem (Sockets)</h3>
            <p>Map network sockets (socket, connect, sendto, recvfrom) to loopback and virtual ethernet interfaces, allowing userspace programs to fetch updates directly over the network.</p>

            <h3>3. pipe2 & IPC</h3>
            <p>Implement <code>sys_pipe2</code> and basic IPC mechanics to support piping shell commands.</p>
        `
    }
};

// Navigation and UI rendering
function loadPage(pageKey) {
    const page = wikiPages[pageKey];
    if (!page) return;

    // Load page title
    document.getElementById('firstHeading').innerText = page.title;

    // Load page content
    const article = document.getElementById('wiki-article');
    article.innerHTML = `
        <p class="subtitle" style="font-style: italic; color: #555555; margin-bottom: 1.5em;">From Spark Wiki, the free documentation portal</p>
        <div class="page-content-wrapper">${page.content}</div>
    `;

    // Update active sidebar link
    document.querySelectorAll('.nav-link').forEach(link => {
        if (link.getAttribute('data-target') === pageKey) {
            link.classList.add('active');
            link.style.fontWeight = 'bold';
            link.style.color = '#000000';
        } else {
            link.classList.remove('active');
            link.style.fontWeight = 'normal';
            link.style.color = '#002bb8';
        }
    });

    // Generate table of contents (TOC) like MediaWiki
    const h3s = article.querySelectorAll('h3');
    if (h3s.length > 0) {
        // Create TOC container if there are h3s
        const tocContainer = document.createElement('div');
        tocContainer.id = "toc";
        
        const tocTitle = document.createElement('div');
        tocTitle.id = "toctitle";
        tocTitle.innerHTML = '<h2>Contents</h2>';
        tocContainer.appendChild(tocTitle);

        const tocUl = document.createElement('ul');
        h3s.forEach((h3, index) => {
            const id = `heading-${index}`;
            h3.setAttribute('id', id);
            
            const li = document.createElement('li');
            li.style.listStyle = 'none';
            
            const numSpan = document.createElement('span');
            numSpan.className = "toc-number";
            numSpan.innerText = `${index + 1}`;
            
            const a = document.createElement('a');
            a.href = `#${id}`;
            a.innerText = h3.innerText;
            a.onclick = (e) => {
                e.preventDefault();
                h3.scrollIntoView({ behavior: 'smooth' });
            };
            
            li.appendChild(numSpan);
            li.appendChild(a);
            tocUl.appendChild(li);
        });
        tocContainer.appendChild(tocUl);
        article.insertBefore(tocContainer, article.querySelector('.page-content-wrapper'));
    }
}

// Initialization
window.addEventListener('DOMContentLoaded', () => {
    // Default to 'about' page
    loadPage('about');

    // Navigation links click events
    document.querySelectorAll('.nav-link').forEach(link => {
        link.addEventListener('click', (e) => {
            e.preventDefault();
            const target = link.getAttribute('data-target');
            if (target) {
                loadPage(target);
            }
        });
    });

    // Search filter logic
    const searchInput = document.getElementById('wiki-search-input');
    searchInput.addEventListener('input', (e) => {
        const query = e.target.value.toLowerCase().trim();
        if (query === '') {
            // Restore navigation list
            document.querySelectorAll('.nav-link[data-target]').forEach(link => {
                link.parentElement.style.display = 'block';
            });
            return;
        }

        // Search tags/titles
        document.querySelectorAll('.nav-link[data-target]').forEach(link => {
            const target = link.getAttribute('data-target');
            const page = wikiPages[target];
            const isMatch = page.title.toLowerCase().includes(query) || 
                            page.subtitle.toLowerCase().includes(query) || 
                            page.content.toLowerCase().includes(query);
            
            if (isMatch) {
                link.parentElement.style.display = 'block';
            } else {
                link.parentElement.style.display = 'none';
            }
        });
    });

    // Global slash shortcut for search bar
    window.addEventListener('keydown', (e) => {
        if (e.key === '/' && document.activeElement !== searchInput) {
            e.preventDefault();
            searchInput.focus();
            searchInput.select();
        }
    });
});
