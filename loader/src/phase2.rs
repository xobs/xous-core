#[cfg(any(feature = "board-baosec", feature = "board-baosor"))]
use ux_api::minigfx::FrameBuffer;
#[cfg(feature = "swap")]
use xous::arch::{SWAP_CFG_VADDR, SWAP_COUNT_VADDR, SWAP_PT_VADDR};

#[cfg(feature = "swap")]
use crate::swap::*;
use crate::{env::EnvVariables, *};
// define an uninhabited stub type for boards without framebuffers
#[cfg(not(any(feature = "board-baosec", feature = "board-baosor")))]
pub trait FrameBuffer {}

/// Phase 2 bootloader
///
/// Set up all the page tables, allocating new root page tables for SATPs and corresponding
/// sub-pages starting from the base of previously copied process data.
pub fn phase_2(cfg: &mut BootConfig, env_variables: EnvVariables, mut _fb: Option<&mut dyn FrameBuffer>) {
    let args = cfg.args;

    // This is the offset in RAM where programs are loaded from.
    let mut process_offset = cfg.sram_start as usize + cfg.sram_size - cfg.init_size;
    println!("\n\nPhase2: Processess start out @ {:08x}", process_offset);

    // Go through all Init processes and the kernel, setting up their
    // page tables and mapping memory to them.
    let mut pid = 2;
    #[cfg(feature = "atsama5d27")]
    let mut ktext_offset = 0;
    #[cfg(feature = "atsama5d27")]
    let mut ktext_virt_offset = 0;
    #[cfg(feature = "atsama5d27")]
    let mut kdata_offset = 0;
    #[cfg(feature = "atsama5d27")]
    let mut kdata_virt_offset = 0;
    #[cfg(feature = "atsama5d27")]
    let mut ktext_size = 0;
    #[cfg(feature = "atsama5d27")]
    let mut kdata_size = 0;
    #[cfg(feature = "atsama5d27")]
    let mut kernel_exception_sp = 0;
    #[cfg(feature = "atsama5d27")]
    let mut kernel_irq_sp = 0;

    #[cfg(feature = "bao1x")]
    let mut trng = bao1x_hal::sce::trng::Trng::new(utralib::generated::HW_TRNG_BASE as usize);
    #[cfg(feature = "bao1x")]
    trng.setup_raw_generation(32); // this is safe to call multiple times to affirm the TRNG state

    #[cfg(feature = "board-baosec")]
    let arg_len = args.iter().count();
    for (_i, tag) in args.iter().enumerate() {
        let mut env_header = crate::env::EnvHeader::default();
        #[allow(unused_mut)]
        let mut pid_env = env_variables.clone();

        #[cfg(feature = "bao1x")]
        {
            let mut seed = [0u8; 32];
            for chunk in seed.chunks_mut(4) {
                chunk.copy_from_slice(&trng.get_u32().unwrap().to_ne_bytes());
            }
            let seed_hex = hex::encode(&seed);
            pid_env.add_var("SEED", &seed_hex);
            #[cfg(feature = "swap")]
            if let Some(hal) = &cfg.swap_hal {
                if let Some(tag) = hal.tag {
                    let tag_hex = hex::encode(tag);
                    pid_env.add_var("SWAP_TAG", &tag_hex);
                }
            }
        }

        let env = env_header.to_bytes(&pid_env);

        if tag.name == u32::from_le_bytes(*b"IniE") {
            let inie = MiniElf::new(&tag);
            println!("\n\nCopying IniE program into memory");
            let allocated = inie.load(cfg, process_offset, pid, &env, IniType::IniE);
            println!("IniE Allocated {:x}", allocated);
            process_offset -= allocated;
            pid += 1;
        } else if tag.name == u32::from_le_bytes(*b"IniF") {
            let inif = MiniElf::new(&tag);
            println!("\n\nMapping IniF program into memory");
            let allocated = inif.load(cfg, process_offset, pid, &env, IniType::IniF);
            println!("IniF Allocated {:x}", allocated);
            process_offset -= allocated;
            pid += 1;
        } else if tag.name == u32::from_le_bytes(*b"IniS") {
            #[cfg(feature = "swap")]
            {
                let inis = MiniElf::new(&tag);
                println!("\n\nMapping IniS program into memory");
                let allocated = inis.load(cfg, process_offset, pid, &env, IniType::IniS);
                println!("IniS Allocated {:x}", allocated);
                process_offset -= allocated;
                pid += 1;
            }
        } else if tag.name == u32::from_le_bytes(*b"XKrn") {
            let xkrn = unsafe { &*(tag.data.as_ptr() as *const ProgramDescription) };
            println!("\n\nCopying kernel into memory");
            let load_size_rounded = ((xkrn.text_size as usize + PAGE_SIZE - 1) & !(PAGE_SIZE - 1))
                + (((xkrn.data_size + xkrn.bss_size) as usize + PAGE_SIZE - 1) & !(PAGE_SIZE - 1));
            #[cfg(not(feature = "atsama5d27"))]
            {
                // ESP32-S31: the kernel is linked at 0x2f030000; the
                // loader copies it to its allocation and maps the linked
                // VAs there - a consistent shifted-identity translation
                // (VA 0x2f030846 -> PA 0x2f03e846) through the cached
                // HP-SRAM region.
                // ESP32-S31: identity in the PSRAM (VA = PA)
                let dest = 0x5030_0000usize; // the data at the base, the text above
                println!("Kernel mapping base: {:x} (phase1 data top {:x})", dest, cfg.kernel_data_top);
                xkrn.load(cfg, dest, 1);
            }
            #[cfg(feature = "atsama5d27")]
            {
                (ktext_offset, kdata_offset, kernel_exception_sp, kernel_irq_sp) =
                    xkrn.load(cfg, process_offset - load_size_rounded, 1);
                (ktext_size, kdata_size, ktext_virt_offset, kdata_virt_offset) = (
                    (xkrn.text_size as usize + PAGE_SIZE - 1) & !(PAGE_SIZE - 1),
                    (((xkrn.data_size + xkrn.bss_size) as usize + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)),
                    xkrn.text_offset as usize,
                    xkrn.data_offset as usize,
                );
            }
            process_offset -= load_size_rounded;
        }
        #[cfg(feature = "board-baosec")]
        if let Some(ref mut fb) = _fb {
            let start = 70;
            let end = 95;
            let increment = (end - start) / arg_len;
            let percentage = start + increment * _i;
            crate::platform::progress_bar(*fb, percentage);
        }
    }

    println!("Done loading.");

    assert!(cfg.init_size & 0xFFF == 0); // check that we didn't mess this assumption up somewhere in the process
    let krn_struct_start = cfg.sram_start as usize + cfg.sram_size - cfg.init_size + cfg.swap_offset;
    #[cfg(feature = "atsama5d27")]
    let krn_l1_pt_addr = cfg.processes[0].ttbr0;
    #[cfg(not(feature = "atsama5d27"))]
    let krn_l1_pt_addr = cfg.processes[0].satp << 12;

    println!("krn_l1_pt_addr: {:08x}", krn_l1_pt_addr);

    #[cfg(not(feature = "atsama5d27"))]
    {
        assert!(krn_struct_start & (PAGE_SIZE - 1) == 0);
        let krn_pg1023_ptr = unsafe { (krn_l1_pt_addr as *const usize).add(1023).read() };

        // Map boot-generated kernel structures into the kernel
        let satp = unsafe { &mut *(krn_l1_pt_addr as *mut PageTable) };
        let kernel_arg_extents = cfg.init_size - (GUARD_MEMORY_BYTES + cfg.swap_offset);
        println!("Kernel argument extents: {:x}", kernel_arg_extents);
        // this is just a manual sanity check, the actual limit varies depending on system config parameters
        assert!(kernel_arg_extents <= 0xD000, "Kernel init structures exceeded allocated region");
        // ESP32-S31: stage the kernel structs (args, rpt, xpt) in PSRAM and
        // map the kernel's argument VAs there.  S-mode cannot access the
        // HP-SRAM (0x2f000000) on this chip - loads/stores are silently
        // dropped or faulted by the APM - so the structs must live in PSRAM.
        #[cfg(feature = "esp32s31")]
        let krn_struct_pa = 0x5034_0000usize;
        // ESP32-S31: encode the kernel's pid (1) in process[0]'s satp ASID
        // field BEFORE staging - the kernel decodes
        // pid = (satp >> 22) & 0x1FF and the image's process[0] tag carries
        // ASID 0 (pid 0 -> PID::new(0) panic in
        // SystemServices::init_from_memory).  phase1 has populated
        // cfg.processes by now; processes 2+ already carry their pid from
        // minielf/phase2 satp_val construction.
        #[cfg(feature = "esp32s31")]
        if !cfg.processes.is_empty() {
            cfg.processes[0].satp |= 1 << 22;
        }
        #[cfg(feature = "esp32s31")]
        unsafe {
            // WORD-granular copy: the PSRAM window drops byte-granular
            // stores (copy_nonoverlapping::<u8> left the destination as
            // 0xaaaaaaaa filler with a few merged fragments, and the
            // kernel then failed its XArg assert inside with_mut -> silent
            // panic-hang after marker '2').  The phase1 text copy uses the
            // same word path and lands; extents is page-aligned.
            core::ptr::copy_nonoverlapping(
                krn_struct_start as *const u32,
                krn_struct_pa as *mut u32,
                kernel_arg_extents / core::mem::size_of::<u32>(),
            );
        }
        // ESP32-S31: the kargs PTEs (identity VA == PA == 0x5034_0000+ in
        // the boot root's slot-320 child) were deleted 2026-10-27: nothing
        // dereferences that VA range any more.  The kernel receives its
        // args/processes/RPT/XPT pointers as KERNEL_ARGUMENT_VA
        // (0xffc0_0000 + delta) via a0-a3 through the M handoff - those
        // ride the krn_l0 init-region leaves (PA = krn_struct_start) in
        // every root.  The staging copy at PA 0x5034_0000 still exists
        // (the loader patches it bare in M-mode; see staged_ip and the
        // "staged RPT marked" block in main.rs) but needs no PTEs.
        #[cfg(not(feature = "esp32s31"))]
        for addr in (0..kernel_arg_extents).step_by(PAGE_SIZE as usize) {
            let pa = addr + krn_struct_start;
            cfg.map_page_32(
                satp,
                pa,
                addr + KERNEL_ARGUMENT_OFFSET,
                FLG_R | FLG_W | FLG_VALID,
                1 as XousPid,
            );
        }
        // ESP32-S31: the HP-SRAM identity mapping (0x2f000000-0x2f060000
        // VA==PA in the boot root) was deleted 2026-10-27.  It was a relic
        // of the XIP era when the kernel was linked at 0x2f03_0000 and of
        // handoff stubs that touched HP tables by identity VA.  The kernel
        // now reaches its text/data/init through krn_l0 (last superpage)
        // and its two HP touchpoints - thread contexts (0xff801000) and
        // the XPRIV mailbox (0xff802000) - through the non-identity kva_l0
        // aliases; M-mode code is untranslated.  A grep of kernel sources
        // confirms no consumer of HP identity VAs remains.
        // ESP32-S31: the peripheral identity map (0x2000_0000+ in the boot
        // root) was deleted 2026-10-27.  The kernel reaches MMIO through
        // last-superpage aliases only: the krn_l0 aliases 0xffe0_0000 UART0,
        // 0xffe0_2000 CACHE_L1, and 0xffe0_4000 SYSTIMER (planted in loader
        // main.rs, present in EVERY root). Services map their own MMIO
        // windows via map_memory.  PMA entry 8 still gates the physical
        // window; the old "every MMIO store faults" era predates the
        // PMA4/8 entries.
        #[cfg(feature = "swap")]
        if SDBG && VDBG {
            // dumps the page with kernel struct data, so we can correlate offsets to data.
            for _i in (0..4096).step_by(32) {
                println!("{:08x}: {:02x?}", krn_struct_start + _i, unsafe {
                    core::slice::from_raw_parts((krn_struct_start + _i) as *const u8, 32)
                });
            }
        }

        // Copy the kernel's "MMU Page 1023" into every process.
        // This ensures a context switch into the kernel can
        // always be made, and that the `stvec` is always valid.
        // Since it's a megapage, all we need to do is write
        // the one address to get all 4MB mapped.
        println!("Mapping MMU page 1023 to all processes");
        for process in cfg.processes[1..].iter() {
            let l1_pt_addr = process.satp << 12;
            unsafe { (l1_pt_addr as *mut usize).add(1023).write(krn_pg1023_ptr) };
        }
    }
    #[cfg(feature = "atsama5d27")]
    {
        // Map boot-generated kernel structures into the kernel
        crate::platform::atsama5d27::boot::map_structs_to_kernel(cfg, krn_l1_pt_addr, krn_struct_start);
        crate::platform::atsama5d27::boot::map_kernel_to_processes(
            cfg,
            ktext_offset,
            ktext_size,
            ktext_virt_offset,
            kdata_offset,
            kdata_size,
            kdata_virt_offset,
            kernel_exception_sp,
            kernel_irq_sp,
            krn_struct_start,
        );
    }
    #[cfg(feature = "swap")]
    {
        use xous::arch::SWAP_STACK_TOP_VADDR;

        // map the swap page table into PID space 2
        let tt_address = cfg.processes[SWAPPER_PID as usize - 1].satp << 12;
        let root = unsafe { &mut *(tt_address as *mut PageTable) };
        let mut swap_pt_vaddr_offset = 0;
        // map page table roots
        for p in 0..cfg.processes.len() {
            // loop is "decomposed" because iterating over processes causes a borrow conflic
            let swap_root = cfg.swap_root[p];
            println!(
                "Mapping root swap PT to PID 2 @paddr {:x} -> vaddr {:x}",
                swap_root,
                SWAP_PT_VADDR + swap_pt_vaddr_offset
            );
            cfg.map_page(
                root,
                swap_root,
                SWAP_PT_VADDR + swap_pt_vaddr_offset,
                FLG_R | FLG_W | FLG_U | FLG_VALID,
                SWAPPER_PID,
            );
            swap_pt_vaddr_offset += PAGE_SIZE;
        }
        // now chase down any entries in the roots, and map valid pages
        for p in 0..cfg.processes.len() {
            let root_pt = unsafe { &mut *(cfg.swap_root[p] as *mut PageTable) };
            for entry in root_pt.entries.iter_mut() {
                if *entry & FLG_VALID != 0 {
                    let paddr = (*entry & !0x3FF) << 2;
                    let vaddr = SWAP_PT_VADDR + swap_pt_vaddr_offset;
                    cfg.map_page(root, paddr, vaddr, FLG_R | FLG_W | FLG_U | FLG_VALID, SWAPPER_PID);
                    // patch the entry to point at the virtual address
                    *entry &= 0x3FF;
                    *entry |= (vaddr & !0xFFF) >> 2;
                    println!("Remapping L2 PT @paddr {:x} -> vaddr {:x}", paddr, vaddr);
                    swap_pt_vaddr_offset += PAGE_SIZE;
                }
            }
        }
        // map the arguments into PID 2
        let swap_spec_ptr = cfg.alloc();
        cfg.map_page(
            root,
            swap_spec_ptr as usize,
            SWAP_CFG_VADDR,
            FLG_R | FLG_W | FLG_U | FLG_VALID,
            SWAPPER_PID,
        );
        // this is safe because:
        //   - swap_spec_ptr is aligned (it's page-aligned even)
        //   - alloc() zeroes the contents
        //   - SwapSpec is a Repr(C), and every element of the struct is valid with a 0's initialization.
        let swap_spec = unsafe { (swap_spec_ptr as *mut SwapSpec).as_mut().unwrap() };
        if let Some(desc) = cfg.swap {
            swap_spec.key.copy_from_slice(&cfg.swap_hal.as_ref().unwrap().get_swap_key());
            swap_spec.pid_count = cfg.init_process_count as u32 + 1;
            // duplicated code from loader/src/phase1.rs/allocate_regions()
            let rpt_pages = cfg.sram_size / PAGE_SIZE;
            let proposed_alloc = rpt_pages * mem::size_of::<XousAlloc>();
            let page_aligned_alloc = (proposed_alloc + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
            swap_spec.rpt_len_pages = (page_aligned_alloc / PAGE_SIZE) as u32;
            swap_spec.rpt_base_phys = cfg.runtime_page_tracker.as_ptr() as usize as u32;
            swap_spec.swap_base = desc.ram_offset;
            swap_spec.swap_len = desc.ram_size;
            (swap_spec.mac_base, swap_spec.mac_len) = cfg.swap_hal.as_ref().unwrap().mac_base_bounds();
            swap_spec.sram_start = cfg.sram_start as u32;
            swap_spec.sram_size = cfg.sram_size as u32;
        }

        // allocate swap count tracker
        {
            let swap_size_usable = crate::swap::derive_usable_swap(swap_spec.swap_len as usize);
            let mut swap_count_start = 0;
            for offset in
                (0..(swap_size_usable / PAGE_SIZE) * core::mem::size_of::<u32>()).step_by(4096).rev()
            {
                let count_page = cfg.alloc() as usize; // this also zeroes the page
                // we want the start page to keep refreshing, because allocations grow *down*, so the
                // last iteration actually contains the base pointer of the count tracker (due to the .rev()
                // on the iterator)
                swap_count_start = count_page;
                cfg.map_page(
                    root,
                    count_page,
                    SWAP_COUNT_VADDR + offset,
                    FLG_R | FLG_W | FLG_U | FLG_VALID,
                    SWAPPER_PID,
                );
            }
            // initialize which pages are used inside the count tracker by marking the MSB
            // this is safe because the count range is contiguous (just freshly allocated), initialized
            // to 0's, and all values are representable inside u32
            let counts: &mut [u32] = unsafe {
                core::slice::from_raw_parts_mut(swap_count_start as *mut u32, swap_size_usable / PAGE_SIZE)
            };
            println!("Claiming 0x{:x} swap pages as used", cfg.last_swap_page);
            for i in 0..cfg.last_swap_page {
                counts[i] = loader::FLG_SWAP_USED;
            }
        }

        // allocate swap private stack
        for i in 0..2 {
            let stack_page = cfg.alloc() as usize;
            cfg.map_page(
                root,
                stack_page,
                SWAP_STACK_TOP_VADDR - PAGE_SIZE * (i + 1),
                FLG_R | FLG_W | FLG_U | FLG_VALID,
                SWAPPER_PID,
            );
        }

        // map any hardware-specific pages into the userspace swapper
        crate::platform::userspace_maps(cfg);
    }

    if VVDBG || SDBG {
        println!("PID1 pagetables:");
        #[cfg(feature = "atsama5d27")]
        debug::print_pagetable(cfg.processes[0].ttbr0);
        #[cfg(not(feature = "atsama5d27"))]
        debug::print_pagetable(cfg.processes[0].satp);
        println!();
        println!();
        for (_pid, process) in cfg.processes[1..].iter().enumerate() {
            println!("PID{} pagetables:", _pid + 2);
            #[cfg(feature = "atsama5d27")]
            debug::print_pagetable(process.ttbr0);
            #[cfg(not(feature = "atsama5d27"))]
            debug::print_pagetable(process.satp);
            println!();
            println!();
        }
    }
    #[cfg(all(feature = "early-printk", not(feature = "esp32s31")))]
    {
        let tt_address = cfg.processes[1 as usize - 1].satp << 12;
        let root = unsafe { &mut *(tt_address as *mut crate::PageTable) };

        // map UART into kernel space for early debug in kernel (before platform init can be called)
        // use map_page_32 because we don't track this in the RPT.
        let uart_base = utralib::HW_UART_BASE;
        cfg.map_page_32(
            root,
            uart_base,
            0xffcf0000, // canonical debug UART location according to the Xous memory map
            FLG_R | FLG_W | FLG_VALID | FLG_A | FLG_D,
            1, // Kernel is PID 1
        );
    }
    #[cfg(all(feature = "debug-print", not(feature = "verilator-only")))]
    // print the kernel's page table mappings as a sanity check on the loader
    if VDBG {
        debug::print_pagetable(cfg.processes[0].satp);
    }

    // Mark pages used by suspend/resume, otherwise they will be handed out to userspace.
    // However, when not doing suspend/resume, it's safe to hand this out because it's always zeroized
    // before use and never re-used on a resume cycle.
    #[cfg(feature = "resume")]
    {
        // Mark all of stack as owned by the kernel, because this region contains the backup arguments.
        // tampering in userspace of the loader stack prior to a resume can be a potent attack vector.
        let rtp_len = cfg.runtime_page_tracker.len();
        for page in cfg.runtime_page_tracker[1 + rtp_len - GUARD_MEMORY_BYTES / PAGE_SIZE..].iter_mut() {
            *page = XousAlloc::from(1);
        }
        // allow susres to claim the suspend/resume marker, assumed to be at the limit of the guard memory
        cfg.runtime_page_tracker[rtp_len - GUARD_MEMORY_BYTES / PAGE_SIZE] = XousAlloc::from(0);
    }

    println!("Runtime Page Tracker: {} bytes", cfg.runtime_page_tracker.len());
    #[cfg(feature = "swap")]
    if SDBG && VVDBG {
        println!("Occupied RPT entries:");
        for (_i, entry) in cfg.runtime_page_tracker.iter().enumerate() {
            if entry.raw_vpn() != 0 {
                println!("  {:x}: {:x} [{}]", _i, entry.raw_vpn(), entry.timestamp());
            }
        }
    }
}

/// This describes the kernel as well as initially-loaded processes
#[repr(C)]
pub struct ProgramDescription {
    /// Physical source address of this program in RAM (i.e. SPI flash).
    /// The image is assumed to contain a text section followed immediately
    /// by a data section.
    pub load_offset: u32,

    /// Start of the virtual address where the .text section will go.
    /// This section will be marked non-writable, executable.
    pub text_offset: u32,

    /// How many bytes of data to load from the source to the target
    pub text_size: u32,

    /// Start of the virtual address of .data and .bss section in RAM.
    /// This will simply allocate this memory and mark it "read-write"
    /// without actually copying any data.
    pub data_offset: u32,

    /// Size of the .data section, in bytes..  This many bytes will
    /// be allocated for the data section.
    pub data_size: u32,

    /// Size of the .bss section, in bytes.
    pub bss_size: u32,

    /// Virtual address entry point.
    pub entrypoint: u32,
}

impl ProgramDescription {
    /// Map this ProgramDescription into RAM.
    /// The program may already have been relocated, and so may be
    /// either on SPI flash or in RAM.  The `load_offset` argument
    /// that is passed in should be used instead of `self.load_offset`
    /// for this reason.
    #[cfg(not(feature = "atsama5d27"))]
    pub fn load(&self, allocator: &mut BootConfig, load_offset: usize, pid: XousPid) {
        assert!(pid != 0);
        println!("Mapping PID {} into offset {:08x}", pid, load_offset);
        let pid_idx = (pid - 1) as usize;
        let is_kernel = pid == 1;
        #[cfg(not(feature = "vexii-test"))]
        let flag_defaults = FLG_R | FLG_W | FLG_VALID | if is_kernel { 0 } else { FLG_U };
        #[cfg(feature = "vexii-test")]
        let flag_defaults = FLG_R | FLG_W | FLG_VALID | FLG_A | if is_kernel { 0 } else { FLG_U };
        let stack_addr = if is_kernel { KERNEL_STACK_TOP } else { USER_STACK_TOP } - 16;
        if is_kernel {
            assert!(self.text_offset as usize == KERNEL_LOAD_OFFSET);
            assert!(((self.text_offset + self.text_size) as usize) < EXCEPTION_STACK_TOP);
            assert!(
                ((self.data_offset + self.data_size + self.bss_size) as usize) < EXCEPTION_STACK_TOP - 16
            );
            assert!(self.data_offset as usize >= KERNEL_LOAD_OFFSET);
        } else {
            assert!(((self.text_offset + self.text_size) as usize) < USER_AREA_END);
            assert!(((self.data_offset + self.data_size) as usize) < USER_AREA_END);
        }

        // SATP must be nonzero
        if allocator.processes[pid_idx].satp != 0 {
            panic!("tried to re-use a process id");
        }

        // Allocate a page to handle the top-level memory translation
        let satp_address = allocator.alloc() as usize;
        allocator.change_owner(pid as XousPid, satp_address);

        // Turn the satp address into a pointer
        let satp = unsafe { &mut *(satp_address as *mut PageTable) };
        if SDBG {
            println!("Kernel root PT address: {:x}", satp_address);
        }
        #[cfg(not(feature = "vexii-test"))]
        allocator.map_page(
            satp,
            satp_address,
            PAGE_TABLE_ROOT_OFFSET,
            FLG_R | FLG_W | FLG_VALID,
            pid as XousPid,
        );
        #[cfg(feature = "vexii-test")]
        allocator.map_page(
            satp,
            satp_address,
            PAGE_TABLE_ROOT_OFFSET,
            FLG_R | FLG_W | FLG_A | FLG_VALID,
            pid as XousPid,
        );
        #[cfg(feature = "swap")]
        allocator.mark_as_wired(satp_address); // don't allow the root PT to be swapped in any process

        // Allocate context for this process
        let thread_address = allocator.alloc() as usize;
        allocator.map_page(satp, thread_address, CONTEXT_OFFSET, FLG_R | FLG_W | FLG_VALID, pid as XousPid);
        #[cfg(feature = "fpu_enabled")]
        {
            let second = allocator.alloc() as usize;
            allocator.map_page(satp, second, CONTEXT_OFFSET + PAGE_SIZE, FLG_R | FLG_W | FLG_VALID, pid as XousPid);
            #[cfg(feature = "swap")]
            allocator.mark_as_wired(second);
        }
        #[cfg(feature = "swap")]
        allocator.mark_as_wired(thread_address); // don't allow the process descriptor to be swapped in any process

        // Allocate stack pages.
        for i in 0..if is_kernel { KERNEL_STACK_PAGE_COUNT } else { STACK_PAGE_COUNT } {
            if i == 0 {
                // Pre-allocate the first stack offset, since it
                // will definitely be used
                // ESP32-S31: keep the kernel stack in PSRAM as well - the
                // HP-SRAM is not reliably readable/writable from S-mode.
                #[cfg(feature = "esp32s31")]
                let sp_page = if is_kernel { 0x5035_0000usize } else { allocator.alloc() as usize };
                if sp_page == 0 && !is_kernel {
                    // XXX the RPT tracker encodes "free" as 0, so alloc()
                    // returns 0 on exhaustion. Mapping the stack's first
                    // page to phys 0 produced the baffling
                    // "couldn't reserve stack: ShareViolation" in kernel
                    // setup. Fail loudly instead.
                    println!(
                        "PHASE2 FATAL: PSRAM page pool exhausted allocating stack for process {}",
                        pid
                    );
                    return;
                }
                #[cfg(not(feature = "vexii-test"))]
                allocator.map_page(
                    satp,
                    sp_page,
                    (stack_addr - PAGE_SIZE * i) & !(PAGE_SIZE - 1),
                    flag_defaults,
                    pid as XousPid,
                );
                #[cfg(feature = "vexii-test")]
                allocator.map_page(
                    satp,
                    sp_page,
                    (stack_addr - PAGE_SIZE * i) & !(PAGE_SIZE - 1),
                    flag_defaults | FLG_D,
                    pid as XousPid,
                );
            } else {
                // Reserve every page other than the 1st stack page
                allocator.map_page(
                    satp,
                    0,
                    (stack_addr - PAGE_SIZE * i) & !(PAGE_SIZE - 1),
                    flag_defaults & !FLG_VALID,
                    pid as XousPid,
                );
            }

            // If it's the kernel, also allocate an exception page
            if is_kernel {
                let sp_page = allocator.alloc() as usize;
                #[cfg(not(feature = "vexii-test"))]
                allocator.map_page(
                    satp,
                    sp_page,
                    (EXCEPTION_STACK_TOP - 16 - PAGE_SIZE * i) & !(PAGE_SIZE - 1),
                    flag_defaults,
                    pid as XousPid,
                );
                #[cfg(feature = "vexii-test")]
                allocator.map_page(
                    satp,
                    sp_page,
                    (EXCEPTION_STACK_TOP - 16 - PAGE_SIZE * i) & !(PAGE_SIZE - 1),
                    flag_defaults | FLG_D,
                    pid as XousPid,
                );
            }
        }

        assert!((self.text_offset as usize & (PAGE_SIZE - 1)) == 0);
        assert!((self.data_offset as usize & (PAGE_SIZE - 1)) == 0);
        if allocator.no_copy {
            assert!((self.load_offset as usize & (PAGE_SIZE - 1)) == 0);
        }

        // Map the process text section into RAM.
        // Either this is on SPI flash at an aligned address, or it
        // has been copied into RAM already.  This is why we ignore `self.load_offset`
        // and use the `load_offset` parameter instead.
        let rounded_data_bss = ((self.data_size + self.bss_size) as usize + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);

        // let load_size_rounded = (self.text_size as usize + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        // ESP32-S31: translated instruction fetches are serviced by a
        // non-coherent I-cache that reads RAM directly; the loader's RAM
        // copy is cache-resident and never delivered.  Execute from the
        // FLASH image instead (the vendor XIP model): self.load_offset is
        // the kernel text's offset inside xous.img at flash 0x200000.
        // ESP32-S31: the text executes from its HP-SRAM copy at
        // 0x2f020000 (paired with the krn_l0 mapping in main.rs; note
        // main.rs repoints every process root[1023] at the shared krn_l0,
        // so these per-root map_page_32 entries end up orphaned - keep
        // the base consistent with main.rs/phase1 regardless).
        #[cfg(feature = "esp32s31")]
        let text_pa_base = 0x2f02_0000usize;
        #[cfg(not(feature = "esp32s31"))]
        let text_pa_base = load_offset + rounded_data_bss;
        #[cfg(feature = "esp32s31")]
        println!(
            "XIP text: VA {:08x}..{:08x} -> flash {:08x}",
            self.text_offset as usize,
            self.text_offset as usize + self.text_size as usize,
            text_pa_base
        );
        for offset in (0..self.text_size as usize).step_by(PAGE_SIZE) {
            if VDBG {
                println!(
                    "   TEXT: Mapping {:08x} -> {:08x}",
                    text_pa_base + offset,
                    self.text_offset as usize + offset
                );
            }
            // Flash pages are not allocator-tracked RAM: write the PTE
            // directly, skipping the region tracker.
            #[cfg(feature = "esp32s31")]
            allocator.map_page_32(
                satp,
                text_pa_base + offset,
                self.text_offset as usize + offset,
                flag_defaults | FLG_X | FLG_VALID,
                pid as XousPid,
            );
            #[cfg(not(feature = "esp32s31"))]
            allocator.map_page(
                satp,
                text_pa_base + offset,
                self.text_offset as usize + offset,
                flag_defaults | FLG_X | FLG_VALID,
                pid as XousPid,
            );
        }

        // Map the process data section into RAM.
        for offset in (0..(self.data_size + self.bss_size) as usize).step_by(PAGE_SIZE as usize) {
            // let page_addr = allocator.alloc();
            if VDBG {
                println!(
                    "   DATA: Mapping {:08x} -> {:08x}",
                    load_offset + offset,
                    self.data_offset as usize + offset
                );
            }
            // ESP32-S31: the kernel is linked at the top of the address
            // space (last superpage) but physically resides in PSRAM
            // (data at 0x50328000; text at 0x2f020000 in HP-SRAM).
            // Map the linked high VA (data_offset) to the PSRAM physical
            // page the image was copied to, instead of the old identity
            // (VA == PA) mapping.
            #[cfg(feature = "esp32s31")]
            allocator.map_page_32(
                satp,
                0x5032_8000usize + offset,
                self.data_offset as usize + offset,
                flag_defaults,
                pid as XousPid,
            );
            #[cfg(not(feature = "esp32s31"))]
            allocator.map_page(
                satp,
                load_offset + offset,
                self.data_offset as usize + offset,
                flag_defaults,
                pid as XousPid,
            );
        }

        // Allocate pages for .bss, if necessary
        let process = &mut allocator.processes[pid_idx];
        process.entrypoint = self.entrypoint as usize;
        process.sp = stack_addr;
        process.env = 0;
        // Sv32: satp.MODE is bit 31 on every RV32 implementation (0x8000_0000);
        // bit 30 is ASID bits and must not be mistaken for a mode encoding.
        // ESP32-S31: writing a satp with ASID bits set from S-mode wedges the
        // core (observed even with MODE=0/bare), so bring up with ASID=0.
        #[cfg(feature = "esp32s31")]
        let satp_val = 0x8000_0000usize | (satp_address >> 12);
        #[cfg(not(feature = "esp32s31"))]
        let satp_val = 0x8000_0000usize | ((pid as usize) << 22) | (satp_address >> 12);
        let _ = pid;
        process.satp = satp_val;
    }
}
