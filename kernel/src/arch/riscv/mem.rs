// SPDX-FileCopyrightText: 2020 Sean Cross <sean@xobs.io>
// SPDX-License-Identifier: Apache-2.0

use core::fmt;

use ::riscv::register::satp;
#[cfg(feature = "gdb-stub")]
use ::riscv::register::sstatus;
use xous_kernel::{MemoryFlags, PID, arch::*};

use crate::arch::process::InitialProcess;
use crate::mem::MemoryManager;

#[cfg(feature = "fpu_enabled")]
pub const THREAD_CONTEXT_AREA: usize = 0xff80_5000;
#[cfg(not(feature = "fpu_enabled"))]
pub const THREAD_CONTEXT_AREA: usize = xous_kernel::arch::THREAD_CONTEXT_AREA;

extern "C" {
    pub fn flush_mmu();
}

/// ESP32-S31: the L1 D-cache is writeback and the hardware page-table
/// walker does not snoop it, so a PTE store that lingers dirty in the
/// cache is invisible to the walker - sfence.vma alone only invalidates
/// the walker's cached translations, it does not write the dirty line
/// back to memory (observed: demand-paged pages re-faulting forever, and
/// a lent page's S bit vanishing before return_page_inner re-read it).
/// Every page-table store must therefore be followed by an L1 writeback
/// BEFORE the sfence.  Full-L1 writeback (SIZE=0) jams the CACHE_SYNC
/// engine on this SoC and locks the CPU bus; a targeted 64B clean
/// completes reliably.  The engine is fed the PHYSICAL address of the
/// PTE: window VAs leave DONE unset forever (the engine's address-range
/// check rejects them), which cost one poll-guard timeout per PTE op.
/// The CACHE_L1 block is PMA-uncached (loader PMA[2]) so register writes
/// reach the engine immediately and the DONE poll sees the live bit.
/// Bounded poll so a stuck engine degrades rather than wedges.
#[cfg(feature = "esp32s31")]
#[inline]
pub unsafe fn flush_pte_phys(pa: usize) {
    let base = crate::platform::esp32s31::CACHE_L1_VMEM as *mut u32;
    base.add(0xa0 / 4).write_volatile(1 << 4); // CACHE_SYNC_MAP: L1 DCACHE
    base.add(0xa4 / 4).write_volatile((pa & !63) as u32); // CACHE_SYNC_ADDR
    base.add(0xa8 / 4).write_volatile(64); // CACHE_SYNC_SIZE: one line
    for _ in 0..2 {
        base.add(0x9c / 4).write_volatile(1 << 2); // WRITEBACK_ENA
        let mut guard = 0u32;
        while base.add(0x9c / 4).read_volatile() & (1 << 4) == 0 {
            guard += 1;
            if guard > 1 << 16 {
                break; // DONE never came; proceed rather than wedge
            }
            core::hint::spin_loop();
        }
    }
    flush_mmu();
}

/// ESP32-S31: writeback-invalidate an entire page of DCACHE lines by
/// physical address. Table pages are read by the HW walker straight from
/// RAM; any store (typed or volatile) otherwise sits in the write-back
/// D-cache until evicted, which is the window of incoherency that produced
/// the stale-child / misrouted-write corruption family.
#[cfg(feature = "esp32s31")]
#[inline]
pub unsafe fn flush_page_phys(pa: usize) {
    let base = crate::platform::esp32s31::CACHE_L1_VMEM as *mut u32;
    base.add(0xa0 / 4).write_volatile(0x1f); // CACHE_SYNC_MAP: all maps
    base.add(0xa4 / 4).write_volatile((pa & !4095) as u32); // CACHE_SYNC_ADDR
    base.add(0xa8 / 4).write_volatile(4096); // CACHE_SYNC_SIZE: whole page
    base.add(0x9c / 4).write_volatile(1 << 3); // WRITEBACK_INV: clean+invalidate
    let mut guard = 0u32;
    while base.add(0x9c / 4).read_volatile() & (1 << 4) == 0 {
        guard += 1;
        if guard > 1 << 18 {
            break;
        }
        core::hint::spin_loop();
    }
    flush_mmu();
}

/// ESP32-S31: flush the child table that backs `virt` in the CURRENT root,
/// entire page. Call after every mutation of an L0 entry.
#[cfg(feature = "esp32s31")]
#[inline]
unsafe fn flush_child_page_of(virt: usize) {
    let vpn1 = (virt >> 22) & 0x3ff;
    let l1e = (PAGE_TABLE_ROOT_OFFSET as *const usize).add(vpn1).read_volatile();
    if l1e & 1 != 0 && l1e & 0xe == 0 {
        flush_page_phys(((l1e >> 10) << 12) as usize);
    }
}
/// ESP32-S31: flush the L1 slot `vpn1` of the CURRENT root table (root PA
/// comes from satp; process roots hold their own L1 tables in PSRAM).
#[cfg(feature = "esp32s31")]
#[inline]
unsafe fn flush_l1_slot(vpn1: usize) {
    let root_pa = (satp::read().bits() & 0x3f_ffff) << 12;
    flush_pte_phys(root_pa + vpn1 * 4);
}

/// ESP32-S31: flush the L0 PTE governing `virt` in the CURRENT address
/// space, addressed by physical address.
#[cfg(feature = "esp32s31")]
#[inline]
unsafe fn flush_pte_of(virt: usize) {
    let vpn1 = (virt >> 22) & 0x3ff;
    let vpn0 = (virt >> 12) & 0x3ff;
    let l1e = (PAGE_TABLE_ROOT_OFFSET as *const usize).add(vpn1).read_volatile();
    if l1e & 1 != 0 && l1e & 0xe == 0 {
        flush_pte_phys(((l1e >> 10) << 12) + vpn0 * 4);
    } else if l1e & 1 != 0 {
        // Superpage leaf: clean the L1 slot's line instead.
        flush_l1_slot(vpn1);
    }
}

unsafe fn zeropage(s: *mut u32) {
    let page = core::slice::from_raw_parts_mut(s, PAGE_SIZE / core::mem::size_of::<u32>());
    page.fill(0);
}

/// ESP32-S31: ensure the CURRENT root's window alias for slot `vpn1`
/// (VA `PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE`) actually points at
/// `child_pa`. Process page tables are copied from the boot template, so a
/// slot's window entry can be stale (pointing at an old child page that has
/// since been recycled as DATA under another process). Writing a table entry
/// through that stale alias splats PTE words into the innocent data page --
/// the mechanism behind the wild-return crashes (jumped `.bss`, PTE-like
/// values in the victim's registers). Repair the window entry before using
/// it: retarget in place when present-but-wrong, allocate via
/// `map_page_inner` when absent.
#[cfg(feature = "esp32s31")]
unsafe fn fix_window_slot(vpn1: usize) {
    let e1 = (PAGE_TABLE_ROOT_OFFSET as *const usize).add(vpn1).read_volatile();
    if e1 & MMUFlags::VALID.bits() == 0 || e1 & 0xE != 0 {
        return; // no child table in this slot (superpage or absent)
    }
    let child_pa = ((e1 >> 10) << 12) as usize;
    let l1e = (PAGE_TABLE_ROOT_OFFSET as *const usize).add(1021).read_volatile();
    if l1e & MMUFlags::VALID.bits() == 0 {
        return; // no window table in this root at all; nothing to repair
    }
    let wtab_pa = ((l1e >> 10) << 12) as usize;
    let wtab_entry = (PAGE_TABLE_OFFSET + 1021 * PAGE_SIZE + vpn1 * 4) as *mut usize;
    let cur = wtab_entry.read_volatile();
    if cur & MMUFlags::VALID.bits() != 0 && ((cur >> 10) << 12) as usize == child_pa {
        return; // window already correct
    }
    if cur & MMUFlags::VALID.bits() == 0 {
        // No window alias for this slot yet: the caller's own
        // `map_page_inner(l0pt_virt, ...)` maintenance creates it.
        return;
    } else {
        // Stale: retarget the window entry at the true child table.
        wtab_entry.write_volatile(((child_pa >> 12) << 10) | MMUFlags::VALID.bits());
        flush_pte_phys(wtab_pa + vpn1 * 4);
        flush_mmu();
    }
}

bitflags! {
    pub struct MMUFlags: usize {
        const NONE      = 0b00_0000_0000;
        const VALID     = 0b00_0000_0001;
        const R         = 0b00_0000_0010;
        const W         = 0b00_0000_0100;
        const X         = 0b00_0000_1000;
        const USER      = 0b00_0001_0000;
        const GLOBAL    = 0b00_0010_0000;
        const A         = 0b00_0100_0000;
        const D         = 0b00_1000_0000;
        const S         = 0b01_0000_0000; // Shared page
        const P         = 0b10_0000_0000; // swaP
    }
}

#[derive(Copy, Clone, Default, PartialEq)]
pub struct MemoryMapping {
    satp: usize,
}

impl core::fmt::Debug for MemoryMapping {
    fn fmt(&self, fmt: &mut core::fmt::Formatter) -> core::result::Result<(), core::fmt::Error> {
        write!(
            fmt,
            "(satp: 0x{:08x}, mode: {}, ASID: {}, PPN: {:08x})",
            self.satp,
            self.satp >> 31,
            self.satp >> 22 & ((1 << 9) - 1),
            (self.satp & ((1 << 22) - 1)) << 12,
        )
    }
}

impl MemoryMapping {
    pub fn satp_bits(&self) -> usize {
        self.satp
    }
}

fn translate_flags(req_flags: MemoryFlags) -> MMUFlags {
    let mut flags = MMUFlags::NONE;

    // TODO for vex-ii:
    // Vexii implement A-flag. In this case, we should not just be setting every
    // readable page to "A", we should add a handler in the IRQ handler that sets "A"
    // when the page is actually read.
    #[cfg(not(feature = "vexii-test"))]
    if req_flags & xous_kernel::MemoryFlags::R == xous_kernel::MemoryFlags::R {
        flags |= MMUFlags::R;
    }
    #[cfg(feature = "vexii-test")]
    if req_flags & xous_kernel::MemoryFlags::R == xous_kernel::MemoryFlags::R {
        flags |= MMUFlags::R | MMUFlags::A;
    }

    // TODO for vex-ii:
    // Vexii implement D-flag. In this case, we should not just be setting every
    // writeable page to "D", we should add a handler in the IRQ handler that sets "D"
    // when the page is actually writte.
    #[cfg(not(feature = "vexii-test"))]
    if req_flags & xous_kernel::MemoryFlags::W == xous_kernel::MemoryFlags::W {
        flags |= MMUFlags::W;
    }
    #[cfg(feature = "vexii-test")]
    if req_flags & xous_kernel::MemoryFlags::W == xous_kernel::MemoryFlags::W {
        flags |= MMUFlags::W | MMUFlags::D;
    }

    if req_flags & xous_kernel::MemoryFlags::X == xous_kernel::MemoryFlags::X {
        flags |= MMUFlags::X;
    }
    if req_flags & xous_kernel::MemoryFlags::P == xous_kernel::MemoryFlags::P {
        flags |= MMUFlags::P;
    }
    flags
}

fn untranslate_flags(req_flags: usize) -> MemoryFlags {
    let req_flags = MMUFlags::from_bits_truncate(req_flags);
    let mut flags = xous_kernel::MemoryFlags::FREE;
    if req_flags & MMUFlags::R == MMUFlags::R {
        flags |= xous_kernel::MemoryFlags::R;
    }
    if req_flags & MMUFlags::W == MMUFlags::W {
        flags |= xous_kernel::MemoryFlags::W;
    }
    if req_flags & MMUFlags::X == MMUFlags::X {
        flags |= xous_kernel::MemoryFlags::X;
    }
    if req_flags & MMUFlags::P == MMUFlags::P {
        flags |= xous_kernel::MemoryFlags::P;
    }
    flags
}

/// Controls MMU configurations.
impl MemoryMapping {
    /// Create a new MemoryMapping with the given SATP value.
    /// Note that the SATP contains a physical address.
    /// The specified address MUST be mapped to `PAGE_TABLE_ROOT_OFFSET`.
    // pub fn set(&mut self, root_addr: usize, pid: PID) {
    //     self.satp: 0x8000_0000 | (((pid as usize) << 22) & (((1 << 9) - 1) << 22)) | (root_addr >> 12)
    // }
    #[allow(dead_code)]
    pub unsafe fn from_raw(&mut self, satp: usize) { self.satp = satp; }

    pub unsafe fn from_init_process(&mut self, init: InitialProcess) { self.satp = init.satp; }

    /// Allocate a brand-new memory mapping. When this memory mapping is created,
    /// it will be ready to use in a new process, however it will have no actual
    /// program code. It will, however, have the following pages mapped:
    ///
    ///     1. The kernel will be mapped to superpage 1023, meaning the kernel can switch to this process and
    ///        do things.
    ///     2. A page will be allocated for superpage 1022, to contain pages for process-specific code.
    ///     3. A page will be allocated for superpage 1021, to contain pages for managing pages.
    ///     4. The root pagetable will be allocated and mapped at 0xff800000, ensuring new superpages can be
    ///        allocated.
    ///     5. A context page will be allocated at 0xff801000, ensuring the process can actually be run.
    ///     6. Individual pagetable mappings are mapped at 0xff400000
    /// At the end of this operation, the following mapping will take place. Note that
    /// names are repeated in the chart below to indicate they are the same page
    /// represented multiple times. Items in brackets are offsets (in `usize`-words)
    /// from the start of the page. For example, offset 1023 on the root pagetable
    /// (address 4092) contains an entry that points to the kernel superpage.
    ///                         +----------------+
    ///                         | Root Pagetable |
    ///                         |      root      |
    ///                         +----------------+
    ///                                  |
    ///                  +---------------+-------------------+------------------+
    ///                  |                                   |                  |
    ///               [1021]                              [1022]             [1023]
    ///                  v                                   v                  v
    ///          +--------------+                    +--------------+       +--------+
    ///          | Level 0/1021 |                    | Level 0/1022 |       | Kernel |
    ///          |   pages_l0   |                    |  process_l0  |       |        |
    ///          +--------------+                    +--------------+       +--------+
    ///                  |                                   |
    ///          +-------+---------+                     +---+-----------+
    ///          |                 |                     |               |
    ///       [1021]            [1022]                  [0]             [1]
    ///          v                 v                     v               v
    ///  +--------------+  +--------------+     +----------------+  +---------+
    ///  | Level 0/1021 |  | Level 0/1022 |     | Root Pagetable |  | Context |
    ///  +--------------+  +--------------+     +----------------+  +---------+
    pub unsafe fn allocate(&mut self, pid: PID) -> Result<(), xous_kernel::Error> {
        if self.satp != 0 {
            return Err(xous_kernel::Error::MemoryInUse);
        }

        let current_pid = crate::arch::process::current_pid();

        crate::mem::MemoryManager::with_mut(|memory_manager| {
            // Address of the root pagetable
            let root_temp_virt = memory_manager.map_zeroed_page(current_pid, false)?;
            let root_phys = super::mem::virt_to_phys(root_temp_virt as usize).unwrap() as usize;
            let root_virt = PAGE_TABLE_ROOT_OFFSET;
            let root_vpn0 = (root_virt as usize >> 12) & ((1 << 10) - 1);
            let root_ppn = ((root_phys >> 12) << 10) | FLG_VALID | FLG_R | FLG_W | FLG_D | FLG_A;

            // Superpage that points to all other pagetables
            let pages_l0_temp_virt = memory_manager.map_zeroed_page(current_pid, false)?;
            let pages_l0_virt = PAGE_TABLE_OFFSET + 4096 * 1021;
            let pages_l0_phys = super::mem::virt_to_phys(pages_l0_temp_virt as usize)? as usize;
            let pages_l0_vpn0 = (pages_l0_virt as usize >> 12) & ((1 << 10) - 1);
            let pages_l0_ppn = ((pages_l0_phys >> 12) << 10) | FLG_VALID | FLG_R | FLG_W | FLG_D | FLG_A;

            // Superpage that points to process-specific pages
            let process_l0_temp_virt = memory_manager.map_zeroed_page(current_pid, false)?;
            let process_l0_virt = PAGE_TABLE_OFFSET + 4096 * 1022;
            let process_l0_phys = super::mem::virt_to_phys(process_l0_temp_virt as usize)? as usize;
            let process_l0_vpn0 = (process_l0_virt as usize >> 12) & ((1 << 10) - 1);
            let process_l0_ppn = ((process_l0_phys >> 12) << 10) | FLG_VALID | FLG_R | FLG_W | FLG_D | FLG_A;

            // Context switch information containing all thread information.
            let context_temp_virt = memory_manager.map_zeroed_page(current_pid, false)?;
            let context_virt = THREAD_CONTEXT_AREA;
            let context_phys = super::mem::virt_to_phys(context_temp_virt as usize)? as usize;
            let context_vpn0 = (context_virt as usize >> 12) & ((1 << 10) - 1);
            let context_ppn = ((context_phys >> 12) << 10) | FLG_VALID | FLG_R | FLG_W | FLG_D | FLG_A;
            #[cfg(feature = "fpu_enabled")]
            let context2_temp_virt = memory_manager.map_zeroed_page(current_pid, false)?;
            #[cfg(feature = "fpu_enabled")]
            let context2_phys = super::mem::virt_to_phys(context2_temp_virt as usize)? as usize;
            #[cfg(feature = "fpu_enabled")]
            let context2_ppn = ((context2_phys >> 12) << 10) | FLG_VALID | FLG_R | FLG_W | FLG_D | FLG_A;

            // Map the kernel into the new process mapping so we can continue
            // execution when it is activated. We can copy this value from our
            // current pagetable mapping.
            let krn_pg1023_ptr = (PAGE_TABLE_ROOT_OFFSET as *const usize).add(1023).read_volatile();
            root_temp_virt.add(1023).write_volatile(krn_pg1023_ptr);

            // Map the process superpage into itself.
            root_temp_virt
                .add(PAGE_TABLE_ROOT_OFFSET >> 22)
                .write_volatile((process_l0_phys >> 12) << 10 | FLG_VALID);

            // Map the pagetable superpage into itself.
            root_temp_virt
                .add(PAGE_TABLE_OFFSET >> 22)
                .write_volatile((pages_l0_phys >> 12) << 10 | FLG_VALID);

            // ESP32-S31: only the kernel superpage (root[1023]) is shared into
            // the new process root.  No identity-mapped hardware/PSRAM L0s are
            // exported any more: the kernel's own MMIO access uses superpage
            // aliases (UART0 at 0xffe00000), page-table walks use the
            // PAGE_TABLE_OFFSET window, and drivers MapMemory their own
            // MMIO/framebuffer into per-process L0s.  This is what stops the
            // graphics server's U=1 fb16 PTE from leaking into every root.
            // XPRIV mailbox alias in the process L0: VA 0xff802000
            // (L1[1022] child, entry 2) -> physical 0x2f06a000.  The
            // interrupt shim (sim_read/sim_write) runs under any process.
            #[cfg(feature = "esp32s31")]
            process_l0_temp_virt.add(2).write_volatile(
                ((utralib::HW_XPRIV_BASE >> 12) << 10)
                    | FLG_VALID
                    | FLG_R
                    | FLG_W
                    | FLG_A
                    | FLG_D,
            );

            // Map the root pagetable and the context page into the new process
            process_l0_temp_virt.add(root_vpn0).write_volatile(root_ppn);
            process_l0_temp_virt.add(context_vpn0).write_volatile(context_ppn);
            #[cfg(feature = "fpu_enabled")]
            process_l0_temp_virt.add(context_vpn0 + 1).write_volatile(context2_ppn);

            // Add the the pagetable superpage to the l0 pagetable.
            pages_l0_temp_virt.add(process_l0_vpn0).write_volatile(process_l0_ppn);
            pages_l0_temp_virt.add(pages_l0_vpn0).write_volatile(pages_l0_ppn);

            // Mark the four pages as being owned by the new process
            memory_manager.move_page_raw(root_phys as *mut usize, pid)?;
            memory_manager.move_page_raw(pages_l0_phys as *mut usize, pid)?;
            memory_manager.move_page_raw(process_l0_phys as *mut usize, pid)?;
            memory_manager.move_page_raw(context_phys as *mut usize, pid)?;
            #[cfg(feature = "fpu_enabled")]
            memory_manager.move_page_raw(context2_phys as *mut usize, pid)?;

            // Unmap our copies of the four pages
            unmap_page_inner(memory_manager, root_temp_virt as usize)?;
            unmap_page_inner(memory_manager, pages_l0_temp_virt as usize)?;
            unmap_page_inner(memory_manager, process_l0_temp_virt as usize)?;
            unmap_page_inner(memory_manager, context_temp_virt as usize)?;
            #[cfg(feature = "fpu_enabled")]
            unmap_page_inner(memory_manager, context2_temp_virt as usize)?;

            // Construct a dummy SATP that we will use to hand memory to the new process.
            self.satp = 0x8000_0000 | ((pid.get() as usize) << 22) | (root_phys as usize >> 12);
            Ok(())
        })?;

        Ok(())
    }

    /// Get the currently active memory mapping.  Note that the actual root pages
    /// may be found at virtual address `PAGE_TABLE_ROOT_OFFSET`.
    /// Get the current mapping.  On the ESP32-S31 the hardware ASID is
    /// always 0 (S-mode satp writes drop ASID bits), so re-derive it from
    /// the tracked CURRENT_PID - otherwise get_pid()/is_kernel() misreport
    /// and kernel page-fault routing treats kernel accesses as user ones.
    pub fn current() -> MemoryMapping {
        let satp_bits = satp::read().bits();
        #[cfg(feature = "esp32s31")]
        let satp_bits = (satp_bits & 0x803F_FFFF) | ((crate::arch::current_pid().get() as usize) << 22);
        MemoryMapping { satp: satp_bits }
    }

    /// Get the "PID" (actually, ASID) from the current mapping
    pub fn get_pid(&self) -> Option<PID> {
        // ESP32-S31: mappings refreshed from the hardware satp carry
        // garbage ASID bits (S-mode satp writes with ASID are dropped,
        // leaving ROM residue) - e.g. ASID 170, which panicked
        // set_current_pid's table lookup.  Out-of-range ASIDs are not
        // PIDs: report them as unallocated instead.
        let asid = (self.satp >> 22) & ((1 << 9) - 1);
        if asid == 0 || asid > crate::services::MAX_PROCESS_COUNT {
            return None;
        }
        PID::new(asid as _)
    }

    pub fn is_allocated(&self) -> bool { self.get_pid().is_some() }

    pub fn is_kernel(&self) -> bool { self.get_pid().map(|v| v.get() == 1).unwrap_or(false) }

    /// Set this mapping as the systemwide mapping.
    /// **Note:** This should only be called from an interrupt in the
    /// kernel, which should be mapped into every possible address space.
    /// As such, this will only have an observable effect once code returns
    /// to userspace.
    pub fn activate(self) -> Result<(), xous_kernel::Error> {
        // unsafe { flush_mmu() }; // redundant - adds 9% time to context switch benchmark when present!
        // Record the intended PID from the satp *value* first (the
        // hardware register loses ASID on this SoC).
        if let Some(pid) = self.get_pid() {
            crate::arch::set_current_pid(pid);
        }
        #[cfg(feature = "esp32s31")]
        {
            // Root L1 tables are only ever allocated from HP-SRAM or the
            // PSRAM pool. A corrupted process record (the log-lend /
            // process-table corruption family) must never get its garbage
            // satp loaded into the MMU - the follow-on accesses fault deep
            // inside the kernel with an unrecoverable state. Refuse instead.
            // 12.50: the pool is 16 MiB now (write delivery proven at every
            // boundary - the old 4 MiB "limit" was the fixed MMU page-size
            // bug's artifact), so the PSRAM half of the whitelist spans the
            // full pool; process roots land throughout it.
            let root_pa = (self.satp & 0x3f_ffff) << 12;
            if self.satp != 0
                && !((0x2f00_0000..0x2f08_0000).contains(&root_pa)
                    || (0x5000_0000..0x5100_0000).contains(&root_pa))
            {
                println!(
                    "activate: refusing corrupt satp {:08x} (root_pa {:08x})",
                    self.satp, root_pa
                );
                return Err(xous_kernel::Error::InternalError);
            }
        }
        #[cfg(feature = "esp32s31")]
        // MODE|PPN only: an S-mode csrw satp that carries ASID bits is
        // silently DROPPED on the ESP32-S31 (observed: satp read back 0
        // after the stub wrote 0x80450322; writes without ASID land).
        satp::write(self.satp & 0x803F_FFFF);
        #[cfg(not(feature = "esp32s31"))]
        satp::write(self.satp);
        unsafe { flush_mmu() };
        Ok(())
    }

    #[allow(dead_code)]
    pub fn phys_to_virt(&self, phys: usize) -> Result<Option<u32>, xous_kernel::Error> {
        let mut found = None;
        let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
        if phys & PAGE_SIZE - 1 != 0 {
            return Err(xous_kernel::Error::BadAlignment);
        }
        for (i, l1_entry) in l1_pt.entries.iter().enumerate() {
            if *l1_entry == 0 {
                continue;
            }
            let _superpage_addr = i as u32 * (1 << 22);

            // Page 1023 is only available to PID1
            if i == 1023 && !self.is_kernel() {
                continue;
            }
            let l0_pt = unsafe { &mut (*((PAGE_TABLE_OFFSET + i * 4096) as *mut LeafPageTable)) };
            for (j, l0_entry) in l0_pt.entries.iter().enumerate() {
                if *l0_entry & 0x7 == 0 {
                    continue;
                }
                let _page_addr = j as u32 * (1 << 12);
                let virt_addr = _superpage_addr + _page_addr;
                let phys_addr = (*l0_entry >> 10) << 12;
                let valid = (l0_entry & MMUFlags::VALID.bits()) != 0;
                let shared = (l0_entry & MMUFlags::S.bits()) != 0;
                if phys_addr == phys && (valid || shared) {
                    if found.is_none() {
                        found = Some(virt_addr);
                    } else {
                        println!("Page is mapped twice within process {:08x}!", phys_addr);
                        return Err(xous_kernel::Error::MemoryInUse);
                    }
                }
            }
        }
        Ok(found)
    }

    pub fn print_map(&self) {
        if !self.is_allocated() {
            println!("Process isn't allocated!");
            return;
        }
        #[cfg(feature = "dump-kernel-pages")]
        // stash the current process space so we know where to return to after dumping kernel pages
        let pid = self.get_pid().map(|v| v.get()).unwrap_or(0);
        println!("Memory Maps for PID {}:", self.get_pid().map(|v| v.get()).unwrap_or(0));
        let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
        for (i, l1_entry) in l1_pt.entries.iter().enumerate() {
            if *l1_entry == 0 {
                continue;
            }
            let _superpage_addr = i as u32 * (1 << 22);
            #[cfg(all(feature = "swap", feature = "renode"))]
            // skip printing the mem-mapped swap for renode targets in swap debug, makes the PT dumps a lot
            // more compact
            if _superpage_addr & 0xF000_0000 == 0xA000_0000 {
                continue;
            }
            println!(
                "    {:4} Superpage for {:08x} @ {:08x} (flags: {:?})",
                i,
                _superpage_addr,
                (*l1_entry >> 10) << 12,
                MMUFlags::from_bits(l1_entry & 0x3ff).unwrap()
            );

            // Page 1023 is only available to PID1
            if i == 1023 && !self.is_kernel() {
                // switch to kernel space if kernel dumps are requested
                #[cfg(feature = "dump-kernel-pages")]
                crate::services::SystemServices::with(|ss| {
                    ss.get_process(PID::new(1).unwrap()).unwrap().mapping.activate().unwrap();
                });
                #[cfg(not(feature = "dump-kernel-pages"))]
                {
                    println!("        <unavailable>");
                    continue;
                }
            }
            // let l0_pt_addr = ((l1_entry >> 10) << 12) as *const u32;
            let l0_pt = unsafe { &mut (*((PAGE_TABLE_OFFSET + i * 4096) as *mut LeafPageTable)) };
            for (j, l0_entry) in l0_pt.entries.iter().enumerate() {
                if *l0_entry & 0x7 == 0 {
                    continue;
                }
                let _page_addr = j as u32 * (1 << 12);
                println!(
                    "        {:4} {:08x} -> {:08x} (flags: {:?})",
                    j,
                    _superpage_addr + _page_addr,
                    (*l0_entry >> 10) << 12,
                    MMUFlags::from_bits(l0_entry & 0x3ff).unwrap()
                );
            }
            // return to the original process space from kernel space
            #[cfg(feature = "dump-kernel-pages")]
            if i == 1023 && pid != 1 {
                crate::services::SystemServices::with(|ss| {
                    ss.get_process(PID::new(pid).unwrap()).unwrap().mapping.activate().unwrap();
                });
            }
        }
        println!("End of map");
    }

    pub fn reserve_address(
        &mut self,
        mm: &mut MemoryManager,
        addr: usize,
        flags: MemoryFlags,
    ) -> Result<(), xous_kernel::Error> {
        #[cfg(feature = "debug-print")]
        if addr >= 0x7ffd_0000 && addr < 0x8000_0000 {
            let pid = crate::arch::current_pid();
            println!("RESV pid {} @ {:08x}", pid.get(), addr);
        }
        let vpn1 = (addr >> 22) & ((1 << 10) - 1);
        let vpn0 = (addr >> 12) & ((1 << 10) - 1);

        let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
        let l0pt_virt = PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE;

        // println!("Reserving memory address {:08x} with flags {:?}", addr, flags);
        // Allocate a new level 1 pagetable entry if one doesn't exist.
        if l1_pt.entries[vpn1] & MMUFlags::VALID.bits() == 0 {
            let pid = crate::arch::current_pid();
            // Allocate a fresh page
            #[cfg(not(feature = "swap"))]
            let l0pt_phys = mm.alloc_page(pid)?;
            #[cfg(feature = "swap")]
            let l0pt_phys = mm.alloc_page_oomable(pid, None)?;

            // Mark this entry as a leaf node (WRX as 0), and indicate
            // it is a valid page by setting "V".
            // ESP32-S31: volatile + cache flush. A typed store here can sit
            // in the D-cache invisible to the HW page walker, so the child
            // table appears to materialize late/never under other roots
            // (the `L1 [256]=0 bogus child` family of faults).
            unsafe { l1_pt.entries.as_mut_ptr().add(vpn1).write_volatile(((l0pt_phys >> 12) << 10) | MMUFlags::VALID.bits()) };
            unsafe { flush_l1_slot(vpn1) };

            // Map the new physical page to the virtual page, so we can access it.
            map_page_inner(mm, pid, l0pt_phys, l0pt_virt, MemoryFlags::W | MemoryFlags::R, false)?;

            // Zero-out the new page
            let page_addr = l0pt_virt as *mut usize;
            unsafe { zeropage(page_addr as *mut u32) };
            #[cfg(feature = "esp32s31")]
            unsafe { flush_page_phys(l0pt_phys) };
        }

        // ESP32-S31: bypass the stale window when the L0 is kernel-reachable;
        #[cfg(feature = "esp32s31")]
        #[cfg(feature = "esp32s31")]
        unsafe { fix_window_slot(vpn1) };
        let l0_pt = &mut unsafe { &mut (*(l0pt_virt as *mut LeafPageTable)) };
        let current_mapping = l0_pt.entries[vpn0];
        if current_mapping & 1 == 1 {
            // ESP32-S31: a loader-provided identity mapping (VA -> same PA:
            // APB/CLIC/etc. windows) already satisfies the reservation; MMIO
            // has no ownership table, so treat it as reserved.
            #[cfg(feature = "esp32s31")]
            if ((current_mapping >> 10) << 12) == addr {
                return Ok(());
            }
            // can't double-reserve pages
            #[cfg(feature = "debug-print")]
            println!(
                "reserve_addr collision @ {:08x}: pte={:08x} (ppn-> {:08x})",
                addr,
                current_mapping,
                (current_mapping >> 10) << 12
            );
            return Err(xous_kernel::Error::ShareViolation);
        }
        l0_pt.entries[vpn0] = translate_flags(flags).bits();
        #[cfg(feature = "esp32s31")]
        unsafe { flush_pte_of(addr) };
        Ok(())
    }

    pub fn unreserve_address(&self, addr: usize) -> Result<(), xous_kernel::Error> {
        let vpn1 = (addr >> 22) & ((1 << 10) - 1);
        let vpn0 = (addr >> 12) & ((1 << 10) - 1);

        let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
        if l1_pt.entries[vpn1] & MMUFlags::VALID.bits() == 0 {
            // No leaf table, so nothing was ever reserved here.
            return Ok(());
        }

        let l0pt_virt = PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE;
        // ESP32-S31: bypass the stale window when the L0 is kernel-reachable;
        #[cfg(feature = "esp32s31")]
        let l0_pt = unsafe { &mut (*(l0pt_virt as *mut LeafPageTable)) };

        // Refuse to touch a live mapping. Only undo reservations.
        // This works under the assumption that the flags going into reserve_address don't already include the
        // valid bit, which I believe is correct because reservations can't mark a page as valid as it
        // hasn't been zero'd yet.
        if l0_pt.entries[vpn0] & MMUFlags::VALID.bits() != 0 {
            return Err(xous_kernel::Error::ShareViolation);
        }

        l0_pt.entries[vpn0] = 0;
        #[cfg(feature = "esp32s31")]
        unsafe { flush_pte_of(addr) };
        Ok(())
    }
}

pub const DEFAULT_MEMORY_MAPPING: MemoryMapping = MemoryMapping { satp: 0 };

/// A single RISC-V page table entry.  In order to resolve an address,
/// we need two entries: the top level, followed by the lower level.
struct RootPageTable {
    entries: [usize; 1024],
}

struct LeafPageTable {
    entries: [usize; 1024],
}

impl fmt::Display for RootPageTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, entry) in self.entries.iter().enumerate() {
            if *entry != 0 {
                writeln!(
                    f,
                    "    {:4} {:08x} -> {:08x} ({})",
                    i,
                    (entry >> 10) << 12,
                    i * (1 << 22),
                    entry & 0xff
                )?;
            }
        }
        Ok(())
    }
}

impl fmt::Display for LeafPageTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, entry) in self.entries.iter().enumerate() {
            if *entry != 0 {
                writeln!(
                    f,
                    "    {:4} {:08x} -> {:08x} ({})",
                    i,
                    (entry >> 10) << 12,
                    i * (1 << 10),
                    entry & 0xff
                )?;
            }
        }
        Ok(())
    }
}

/// When we allocate pages, they are owned by the kernel so we can zero
/// them out.  After that is done, hand the page to the user.
pub fn hand_page_to_user(virt: *mut u8) -> Result<(), xous_kernel::Error> {
    let virt = virt as usize;
    let vpn1 = (virt >> 22) & ((1 << 10) - 1);
    let vpn0 = (virt >> 12) & ((1 << 10) - 1);
    let vpo = virt & ((1 << 12) - 1);

    assert!(vpn1 < 1024);
    assert!(vpn0 < 1024);
    assert!(vpo < 4096);

    // The root (l1) pagetable is defined to be mapped into our virtual
    // address space at this address.
    let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
    let l1_pt = &mut l1_pt.entries;

    // Subsequent pagetables are defined as being mapped starting at
    // PAGE_TABLE_OFFSET
    let l0pt_virt = PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE;
    // ESP32-S31: bypass the stale window when the L0 is kernel-reachable;
    #[cfg(feature = "esp32s31")]
    #[cfg(feature = "esp32s31")]
    unsafe { fix_window_slot(vpn1) };
    let l0_pt = &mut unsafe { &mut (*(l0pt_virt as *mut LeafPageTable)) };

    // If the level 1 pagetable doesn't exist, then this address isn't valid.
    if l1_pt[vpn1] & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }

    // Ensure the entry hasn't already been mapped.
    if l0_pt.entries[vpn0] & 1 == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }

    // Add the USER flag to the entry
    l0_pt.entries[vpn0] |= MMUFlags::USER.bits();
    unsafe { flush_pte_of(virt) };

    Ok(())
}

#[cfg(feature = "gdb-stub")]
pub fn peek_memory<T>(addr: *mut T) -> Result<T, xous_kernel::Error> {
    let virt = addr as usize;
    let vpn1 = (virt >> 22) & ((1 << 10) - 1);
    let vpn0 = (virt >> 12) & ((1 << 10) - 1);
    let vpo = virt & ((1 << 12) - 1);

    assert!(vpn1 < 1024);
    assert!(vpn0 < 1024);
    assert!(vpo < 4096);

    // The root (l1) pagetable is defined to be mapped into our virtual
    // address space at this address.
    let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
    let l1_pt = &mut l1_pt.entries;

    // Subsequent pagetables are defined as being mapped starting at
    // PAGE_TABLE_OFFSET
    let l0pt_virt = PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE;
    // ESP32-S31: bypass the stale window when the L0 is kernel-reachable;
    #[cfg(feature = "esp32s31")]
    #[cfg(feature = "esp32s31")]
    unsafe { fix_window_slot(vpn1) };
    let l0_pt = &mut unsafe { &mut (*(l0pt_virt as *mut LeafPageTable)) };

    // If the level 1 pagetable doesn't exist, then this address isn't valid.
    if l1_pt[vpn1] & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }

    // Ensure the entry has already been mapped, and that we're allowed
    // to read it.
    if l0_pt.entries[vpn0] & (MMUFlags::R | MMUFlags::VALID).bits() != (MMUFlags::R | MMUFlags::VALID).bits()
    {
        return Err(xous_kernel::Error::BadAddress);
    }

    // Enable supervisor access to user mode
    unsafe { sstatus::set_sum() };

    // Perform the read
    let val = unsafe { addr.read_volatile() };

    // Remove supervisor access to user mode
    unsafe { sstatus::clear_sum() };

    Ok(val)
}

#[cfg(all(feature = "gdb-stub", not(feature = "bao1x")))]
pub fn poke_memory<T>(addr: *mut T, val: T) -> Result<(), xous_kernel::Error> {
    let virt = addr as usize;
    let vpn1 = (virt >> 22) & ((1 << 10) - 1);
    let vpn0 = (virt >> 12) & ((1 << 10) - 1);
    let vpo = virt & ((1 << 12) - 1);

    assert!(vpn1 < 1024);
    assert!(vpn0 < 1024);
    assert!(vpo < 4096);

    // The root (l1) pagetable is defined to be mapped into our virtual
    // address space at this address.
    let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
    let l1_pt = &mut l1_pt.entries;

    // Subsequent pagetables are defined as being mapped starting at
    // PAGE_TABLE_OFFSET
    let l0pt_virt = PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE;
    // ESP32-S31: bypass the stale window when the L0 is kernel-reachable;
    #[cfg(feature = "esp32s31")]
    #[cfg(feature = "esp32s31")]
    unsafe { fix_window_slot(vpn1) };
    let l0_pt = &mut unsafe { &mut (*(l0pt_virt as *mut LeafPageTable)) };

    // If the level 1 pagetable doesn't exist, then this address isn't valid.
    if l1_pt[vpn1] & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }

    // Ensure the entry has been mapped.
    if l0_pt.entries[vpn0] & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }

    // Ensure we're allowed to read it.
    let was_writable = l0_pt.entries[vpn0] & MMUFlags::W.bits() != 0;

    // Add the WRITE bit, which allows us to patch things like
    // program code.
    if !was_writable {
        l0_pt.entries[vpn0] |= MMUFlags::W.bits();
        unsafe { flush_pte_of(virt) };
    }

    // Enable supervisor access to user mode
    unsafe { sstatus::set_sum() };

    // Perform the write
    unsafe { addr.write_volatile(val) };

    // Remove supervisor access to user mode
    unsafe { sstatus::clear_sum() };

    // Remove the WRITE bit if it wasn't previously set
    if !was_writable {
        l0_pt.entries[vpn0] &= !MMUFlags::W.bits();
        unsafe { flush_pte_of(virt) };
    }

    Ok(())
}

#[cfg(all(feature = "gdb-stub", feature = "bao1x"))]
/// This routine looks like it *works* insofar as it really maps a RRAM page into RAM and patches it,
/// but things like single stepping still don't work.
pub fn poke_memory<T: core::fmt::Debug>(addr: *mut T, val: T) -> Result<(), xous_kernel::Error> {
    let virt = addr as usize;
    let vpn1 = (virt >> 22) & ((1 << 10) - 1);
    let vpn0 = (virt >> 12) & ((1 << 10) - 1);
    let vpo = virt & ((1 << 12) - 1);

    assert!(vpn1 < 1024);
    assert!(vpn0 < 1024);
    assert!(vpo < 4096);

    // The root (l1) pagetable is defined to be mapped into our virtual
    // address space at this address.
    let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
    let l1_pt = &mut l1_pt.entries;

    // Subsequent pagetables are defined as being mapped starting at
    // PAGE_TABLE_OFFSET
    let l0pt_virt = PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE;
    // ESP32-S31: bypass the stale window when the L0 is kernel-reachable;
    #[cfg(feature = "esp32s31")]
    #[cfg(feature = "esp32s31")]
    unsafe { fix_window_slot(vpn1) };
    let l0_pt = &mut unsafe { &mut (*(l0pt_virt as *mut LeafPageTable)) };

    // If the level 1 pagetable doesn't exist, then this address isn't valid.
    if l1_pt[vpn1] & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }

    // Ensure the entry has been mapped.
    if l0_pt.entries[vpn0] & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }

    // Ensure we're allowed to read it.
    let was_writable = l0_pt.entries[vpn0] & MMUFlags::W.bits() != 0;

    if l0_pt.entries[vpn0] & MMUFlags::P.bits != 0 {
        return Err(xous_kernel::Error::StorageError); // can't access because it's swapped out
    }

    // check the physical location: if it's in RRAM, we're going to have to patch this into RAM
    let pa = virt_to_phys(virt)?;
    if pa >= utralib::HW_RERAM_MEM + bao1x_api::offsets::RRAM_STORAGE_LEN && pa < utralib::HW_SRAM_MEM {
        // don't allow debug access to the keystore
        return Err(xous_kernel::Error::BadAddress);
    }

    // Enable supervisor access to user mode
    unsafe { sstatus::set_sum() };

    if pa >= utralib::HW_RERAM_MEM && pa < utralib::HW_RERAM_MEM + bao1x_api::offsets::RRAM_STORAGE_LEN {
        // this also forces the writeable bit
        let v_backing =
            MemoryManager::with_mut(|mm| mm.map_zeroed_page(crate::arch::process::current_pid(), true))?;
        let p_backing = virt_to_phys(v_backing as usize)?;
        let v_slice = unsafe { core::slice::from_raw_parts_mut(v_backing, PAGE_SIZE / size_of::<usize>()) };
        let s_page = addr as usize & !4095;
        let src_slice =
            unsafe { core::slice::from_raw_parts(s_page as *mut usize, PAGE_SIZE / size_of::<usize>()) };
        v_slice.copy_from_slice(src_slice);
        // println!("copied from {:x}: {:x?}", s_page, &v_slice[..16]);

        // v_slice now has a copy of src_slice. Unmap src_slice and replace with v_slice.
        // currently, we just leak memory until we run out if we're doing this trick to map pages into memory.
        let flags = l0_pt.entries[vpn0] & 0x3FF;
        let ppn1 = (p_backing >> 22) & ((1 << 12) - 1);
        let ppn0 = (p_backing >> 12) & ((1 << 10) - 1);
        l0_pt.entries[vpn0] = (ppn1 << 20) | (ppn0 << 10) | flags | MMUFlags::W.bits();

        // at this point, the page table now points to the physical memory.
        // println!("flushing mmu {:x?} <- {:x?} {} {:x}", addr, val, size_of::<T>(), flags);
        bao1x_hal::cache_flush();
        unsafe { flush_pte_of(virt) };
    } else if !was_writable {
        // Add the WRITE bit, which allows us to patch things like
        // program code.
        l0_pt.entries[vpn0] |= MMUFlags::W.bits();
        unsafe { flush_pte_of(virt) };
    }
    // Perform the write
    unsafe { addr.write_volatile(val) };
    bao1x_hal::cache_flush();

    // Remove supervisor access to user mode
    unsafe { sstatus::clear_sum() };

    // Remove the WRITE bit if it wasn't previously set
    if !was_writable {
        l0_pt.entries[vpn0] &= !MMUFlags::W.bits();
        unsafe { flush_pte_of(virt) };
    }

    Ok(())
}

/// Map the given page to the specified process table.  If necessary,
/// allocate a new page.
///
/// # Errors
///
/// * OutOfMemory - Tried to allocate a new pagetable, but ran out of memory.
pub fn map_page_inner(
    mm: &mut MemoryManager,
    pid: PID,
    phys: usize,
    virt: usize,
    req_flags: MemoryFlags,
    map_user: bool,
) -> Result<(), xous_kernel::Error> {
    // ESP32-S31: every PTE manipulation below rides the CURRENT root's
    // self-map (0xff80_0000) and window (0xff40_0000) alias. If `pid`'s
    // address space is not the active root, those writes land in whoever
    // was activated last -- this was the corruption family (borrow records
    // mapped into the wrong root, returns failing with "page wasn't
    // shared", records splating kernel tables). Activate the destination
    // root first, then restore the original on exit.
    let cur = crate::arch::process::current_pid();
    if cur != pid {
        // While a FOREIGN root is active, an S-mode trap would save the
        // interrupted thread's frame through PROCESS into a context page
        // selected by the foreign root - the frame lands in another
        // process's memory (the "function pointer becomes a stack address"
        // corruption seen under LCD bus load). Mask SIE for the window.
        let sie = ::riscv::register::sstatus::read().sie();
        unsafe { ::riscv::register::sstatus::clear_sie() };
        crate::services::SystemServices::with(|ss| ss.get_process(pid)?.activate())?;
        let inner = map_page_inner_impl(mm, pid, phys, virt, req_flags, map_user);
        let rest = crate::services::SystemServices::with(|ss| ss.get_process(cur).and_then(|p| p.activate()));
        if sie {
            unsafe { ::riscv::register::sstatus::set_sie() };
        }
        return match (inner, rest) { (Ok(_), Ok(_)) => Ok(()), (Err(e), _) => Err(e), (_, Err(e)) => Err(e) };
    }
    map_page_inner_impl(mm, pid, phys, virt, req_flags, map_user)
}

fn map_page_inner_impl(
    mm: &mut MemoryManager,
    pid: PID,
    phys: usize,
    virt: usize,
    req_flags: MemoryFlags,
    map_user: bool,
) -> Result<(), xous_kernel::Error> {
    let ppn1 = (phys >> 22) & ((1 << 12) - 1);
    let ppn0 = (phys >> 12) & ((1 << 10) - 1);
    let ppo = phys & ((1 << 12) - 1);

    let vpn1 = (virt >> 22) & ((1 << 10) - 1);
    let vpn0 = (virt >> 12) & ((1 << 10) - 1);
    let vpo = virt & ((1 << 12) - 1);

    let flags = translate_flags(req_flags) | if map_user { MMUFlags::USER } else { MMUFlags::NONE };

    assert!(ppn1 < 4096);
    assert!(ppn0 < 1024);
    assert!(ppo < 4096);
    assert!(vpn1 < 1024);
    assert!(vpn0 < 1024);
    assert!(vpo < 4096);
    assert!((virt & 0xfff) == 0);

    // The root (l1) pagetable is defined to be mapped into our virtual
    // address space at 0xff80_0000.
    let l1_pt = PAGE_TABLE_ROOT_OFFSET as *mut usize;

    // Subsequent pagetables are defined as being mapped starting at
    // offset 0xff40_0000.
    let l0_pt = (PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE) as *mut usize;

    // Allocate a new level 1 pagetable entry if one doesn't exist.
    if unsafe { l1_pt.add(vpn1).read_volatile() } & MMUFlags::VALID.bits() == 0 {
        // Allocate a fresh page for the level 1 page table.
        #[cfg(not(feature = "swap"))]
        let l0_pt_phys = mm.alloc_page(pid)?;
        #[cfg(feature = "swap")]
        let l0_pt_phys = mm.alloc_page_oomable(pid, None)?;

        unsafe {
            l1_pt.add(vpn1).write_volatile(((l0_pt_phys >> 12) << 10) | MMUFlags::VALID.bits());
            flush_l1_slot(vpn1);
        }

        // Map the new physical page to the virtual page, so we can access it.
        map_page_inner(mm, pid, l0_pt_phys, l0_pt as usize, MemoryFlags::W | MemoryFlags::R, false)?;
        // The window alias for this slot may still be in the TLB pointing
        // at the slot's PREVIOUS child page (freed and since recycled as
        // data). flush_pte_of() above is D-cache only; without an sfence
        // the zeropage below lands on that recycled data page and zeroes
        // 4 KiB of some process's memory (the null-pointer corruption).
        #[cfg(feature = "esp32s31")]
        unsafe { flush_mmu() };

        // Zero-out the new page
        unsafe { zeropage(l0_pt as *mut u32) };
        #[cfg(feature = "esp32s31")]
        unsafe { flush_page_phys(l0_pt_phys) };
    }

    #[cfg(feature = "esp32s31")]
    unsafe { fix_window_slot(vpn1) };
    // Ensure the entry hasn't already been mapped.
    if unsafe { l0_pt.add(vpn0).read_volatile() } & 1 != 0 {
        let existing = unsafe { l0_pt.add(vpn0).read_volatile() };
        // ESP32-S31: re-mapping a page to the same physical address (the
        // loader-provided identity MMIO window) is a no-op success.  Compare
        // the physical address only: the loader's ident entries carry USER,
        // while this request (map_user=false here; hand_page_to_user widens
        // permissions later) does not - a same-PA remap is idempotent and
        // the existing USER mapping is a superset of what we would install.
        #[cfg(feature = "esp32s31")]
        if ((existing >> 10) << 12) == phys {
            return Ok(());
        }
        klog!("Page {:08x} already allocated!", virt);
        return Err(xous_kernel::Error::MemoryInUse);
    }
    // TRIPWIRE (esp32s31): a USER mapping whose physical page is still
    // owned by the KERNEL (RPT owner=1) is always a wild write - a legit
    // user page is owned by its process by the time it is mapped. Catches
    // the exact writer of the bogus "page-table page as user stack" PTEs
    // seen under LCD load, with the process/VA/PA and the active root.
    #[cfg(feature = "esp32s31")]
    if map_user && pid.get() != 1 && crate::mem::MemoryManager::rpt_owner_of(phys) == Some(1) {
            let ra: usize;
            unsafe { core::arch::asm!("mv {}, ra", out(reg) ra) };
            println!(
                "BADPTE pid={} va={:08x} pa={:08x} satp={:08x} ra={:08x}",
                pid.get(),
                virt,
                phys,
                satp::read().bits(),
                ra
            );
    }
    unsafe {
        l0_pt.add(vpn0).write_volatile(
            (ppn1 << 20) | (ppn0 << 10) | (flags | MMUFlags::VALID | MMUFlags::D | MMUFlags::A).bits(),
        )
    };
    unsafe { flush_pte_of(virt) };
    // D-cache flush above makes the PTE visible to the hardware walker;
    // the sfence makes it visible to the CPU's own cached translations
    // (stale entries survive otherwise when a VA is re- or up-graded).
    #[cfg(feature = "esp32s31")]
    unsafe { flush_mmu() };

    Ok(())
}

/// Get the pagetable entry for a given address, or `Err()` if the address is invalid
pub fn pagetable_entry(addr: usize) -> Result<*mut usize, xous_kernel::Error> {
    if addr & 3 != 0 {
        return Err(xous_kernel::Error::BadAlignment);
    }
    let vpn1 = (addr >> 22) & ((1 << 10) - 1);
    let vpn0 = (addr >> 12) & ((1 << 10) - 1);
    assert!(vpn1 < 1024);
    assert!(vpn0 < 1024);

    let l1_pt = unsafe { &(*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
    let l1_pte = l1_pt.entries[vpn1];
    if l1_pte & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }
    #[cfg(feature = "esp32s31")]
    if l1_pte & 0xE == 0 {
        unsafe { fix_window_slot(vpn1) };
    }
    Ok((PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE + vpn0 * 4) as *mut usize)
}

/// Ummap the given page from the specified process table.  Never allocate a new
/// page.
///
/// # Returns
///
/// The physical address for the page that was just unmapped
///
/// # Errors
///
/// * BadAddress - Address was not already mapped.

pub fn unmap_page_inner(_mm: &mut MemoryManager, virt: usize) -> Result<usize, xous_kernel::Error> {
    let entry = pagetable_entry(virt)?;

    let phys = (unsafe { entry.read_volatile() } >> 10) << 12;
    unsafe { entry.write_volatile(0) };
    unsafe { flush_pte_of(virt) };

    Ok(phys)
}

/// Move a page from one address space to another.
pub fn move_page_inner(
    mm: &mut MemoryManager,
    src_space: &MemoryMapping,
    src_addr: *mut u8,
    dest_pid: PID,
    dest_space: &MemoryMapping,
    dest_addr: *mut u8,
) -> Result<(), xous_kernel::Error> {
    let entry = pagetable_entry(src_addr as usize)?;
    let previous_entry = unsafe { entry.read_volatile() };
    if previous_entry & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }
    // Invalidate the old entry
    unsafe { entry.write_volatile(0) };
    unsafe { flush_pte_of(src_addr as usize) };

    dest_space.activate()?;
    let phys = previous_entry >> 10 << 12;
    let flags = untranslate_flags(previous_entry);

    let result = map_page_inner(mm, dest_pid, phys, dest_addr as usize, flags, dest_pid.get() != 1);

    // Switch back to the original address space and return
    src_space.activate().unwrap();
    result
}

/// Determine if a virtual page has been lent.
pub fn page_is_lent(src_addr: *mut u8) -> bool {
    pagetable_entry(src_addr as usize)
        .map_or(false, |v| unsafe { v.read_volatile() } & MMUFlags::S.bits() != 0)
}

/// Mark the given virtual address as being lent.  If `writable`, clear the
/// `valid` bit so that this process can't accidentally write to this page while
/// it is lent.
///
/// This uses the `RWS` fields to keep track of the following pieces of information:
///
/// * **PTE[8]**: This is set to `1` indicating the page is lent
/// * **PTE[9]**: This is `1` if the page was previously writable
///
/// # Returns
///
/// # Errors
///
/// * **BadAlignment**: The page isn't 4096-bytes aligned
/// * **BadAddress**: The page isn't allocated
pub fn lend_page_inner(
    mm: &mut MemoryManager,
    src_space: &MemoryMapping,
    src_addr: *mut u8,
    dest_pid: PID,
    dest_space: &MemoryMapping,
    dest_addr: *mut u8,
    mutable: bool,
) -> Result<usize, xous_kernel::Error> {
    //klog!("***lend - src: {:08x} dest: {:08x}***", src_addr as u32, dest_addr as u32);
    let entry = pagetable_entry(src_addr as usize)?;
    let current_entry = unsafe { entry.read_volatile() };
    let phys = (current_entry >> 10) << 12;

    // If we try to share a page that's not ours, that's just wrong.
    if current_entry & MMUFlags::VALID.bits() == 0 {
        // klog!("Not valid");
        return Err(xous_kernel::Error::ShareViolation);
    }

    // If we try to share a page that's already shared, that's a sharing
    // violation.
    if current_entry & MMUFlags::S.bits() != 0 {
        // klog!("Already shared");
        return Err(xous_kernel::Error::ShareViolation);
    }

    // Strip the `VALID` flag, and set the `SHARED` flag.
    let new_entry = (current_entry & !MMUFlags::VALID.bits()) | MMUFlags::S.bits();
    unsafe { entry.write_volatile(new_entry) };

    // ESP32-S31: trace Shared-bit writes inside the stack superpage
    // (slot 511) - a lent page there collides with process stack frames.
    #[cfg(feature = "esp32s31")]
    if (src_addr as usize) >= 0x7fc0_0000 {
        let sepc: usize;
        unsafe { core::arch::asm!("csrr {}, sepc", out(reg) sepc) };
    }

    // Ensure the change takes effect.
    unsafe { flush_pte_of(src_addr as usize) };

    // Mark the page as Writable in new process space if it's writable here.
    let new_flags = if mutable && (new_entry & MMUFlags::W.bits()) != 0 {
        MemoryFlags::R | MemoryFlags::W
    } else {
        MemoryFlags::R
    };

    // Switch to the new address space and map the page
    dest_space.activate()?;
    let result = map_page_inner(mm, dest_pid, phys, dest_addr as usize, new_flags, dest_pid.get() != 1);
    unsafe { flush_pte_of(dest_addr as usize) };

    // Switch back to our process space
    src_space.activate().unwrap();

    // Return the new address.
    result.map(|_| phys)
}

/// Return a page from `src_space` back to `dest_space`.
pub fn return_page_inner(
    _mm: &mut MemoryManager,
    src_space: &MemoryMapping,
    src_addr: *mut u8,
    _dest_pid: PID,
    dest_space: &MemoryMapping,
    dest_addr: *mut u8,
) -> Result<usize, xous_kernel::Error> {
    //klog!("***return - src: {:08x} dest: {:08x}***", src_addr as u32, dest_addr as u32);
    let src_entry = pagetable_entry(src_addr as usize)?;
    let src_entry_value = unsafe { src_entry.read_volatile() };
    let phys = (src_entry_value >> 10) << 12;

    // If the page is not valid in this program, we can't return it.
    if src_entry_value & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::ShareViolation);
    }

    // Mark the page as `Free`, which unmaps it.
    unsafe { src_entry.write_volatile(0) };
    unsafe { flush_pte_of(src_addr as usize) };

    // Switch to the destination address space
    dest_space.activate()?;
    let dest_entry = pagetable_entry(dest_addr as usize).expect("page wasn't lent in destination space");
    let dest_entry_value = unsafe { dest_entry.read_volatile() };
    // If the page wasn't marked as `Shared` in the destination address space,
    // treat that as an error.
    if dest_entry_value & MMUFlags::S.bits() == 0 {
        panic!("page wasn't shared in destination space");
    }

    #[cfg(feature = "swap")]
    // Clear the `SHARED` bit, and set the `VALID` bit.
    unsafe {
        dest_entry.write_volatile(dest_entry_value & !(MMUFlags::S).bits() | MMUFlags::VALID.bits())
    };
    #[cfg(not(feature = "swap"))]
    // Clear the `SHARED` and `PREVIOUSLY-WRITABLE` bits, and set the `VALID` bit.
    unsafe {
        dest_entry
            .write_volatile(dest_entry_value & !(MMUFlags::S | MMUFlags::P).bits() | MMUFlags::VALID.bits())
    };

    unsafe { flush_pte_of(dest_addr as usize) };

    // Swap back to our previous address space
    src_space.activate().unwrap();
    Ok(phys)
}

pub fn virt_to_phys(virt: usize) -> Result<usize, xous_kernel::Error> {
    let vpn1 = (virt >> 22) & ((1 << 10) - 1);
    let vpn0 = (virt >> 12) & ((1 << 10) - 1);

    // The root (l1) pagetable is defined to be mapped into our virtual
    // address space at this address.
    let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
    let l1_pt = &mut l1_pt.entries;

    // Subsequent pagetables are defined as being mapped starting at
    // offset 0x0020_0004, so 4 must be added to the ppn1 value.
    let l0pt_virt = PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE;
    // ESP32-S31: bypass the stale window when the L0 is kernel-reachable;
    #[cfg(feature = "esp32s31")]
    #[cfg(feature = "esp32s31")]
    unsafe { fix_window_slot(vpn1) };
    let l0_pt = &mut unsafe { &mut (*(l0pt_virt as *mut LeafPageTable)) };

    // If the level 1 pagetable doesn't exist, then this address is invalid
    if l1_pt[vpn1] & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::BadAddress);
    }

    // If the page is "Valid" but shared, issue a sharing violation
    if l0_pt.entries[vpn0] & MMUFlags::S.bits() != 0 {
        return Err(xous_kernel::Error::ShareViolation);
    }

    // Ensure the entry hasn't already been mapped.
    if l0_pt.entries[vpn0] & MMUFlags::VALID.bits() == 0 {
        // The memory has been reserved, but isn't pointing anywhere yet.
        if l0_pt.entries[vpn0] != 0 {
            return Err(xous_kernel::Error::MemoryInUse);
        }

        // The address hasn't been allocated
        return Err(xous_kernel::Error::BadAddress);
    }
    Ok((l0_pt.entries[vpn0] >> 10) << 12)
}

#[allow(dead_code)]
pub fn virt_to_phys_pid(pid: PID, virt: usize) -> Result<usize, xous_kernel::Error> {
    use crate::services::SystemServices;

    let current_pid = SystemServices::with(|ss| ss.current_pid());

    /// Ensures switching back to the source memory space whenever this function returns
    /// in successful and error cases
    struct SwitchBackGuard(PID);
    impl Drop for SwitchBackGuard {
        fn drop(&mut self) {
            SystemServices::with(|ss| {
                let p = ss.get_process(self.0).expect("current process");
                p.mapping.activate().ok();
            });
        }
    }

    let _guard = SwitchBackGuard(current_pid);

    SystemServices::with(|ss| {
        let target_process = ss.get_process(pid).or_else(|_| Err(xous_kernel::Error::InvalidPID))?;
        target_process.mapping.activate().or_else(|_| Err(xous_kernel::Error::InvalidPID))?;

        virt_to_phys(virt)
    })
}

pub fn ensure_page_exists_inner(address: usize) -> Result<usize, xous_kernel::Error> {
    // Disallow mapping memory outside of user land
    if !MemoryMapping::current().is_kernel() && address >= USER_AREA_END {
        return Err(xous_kernel::Error::OutOfMemory);
    }
    let virt = address & !0xfff;
    let entry = crate::arch::mem::pagetable_entry(virt).or(Err(xous_kernel::Error::BadAddress))?;
    // let entry = crate::arch::mem::pagetable_entry(virt).or_else(|e| {
    //     // klog!("Error in mem: {:?}", e);
    //     panic!("Page doesn't exist: {:08x}", address);
    //     Err(xous_kernel::Error::BadAddress)
    // })?;
    let current_entry = unsafe { entry.read_volatile() };

    #[cfg(feature = "esp32s31")]
    if address >= 0x7fc0_0000 {
    }

    let flags = current_entry & 0x3ff;

    #[cfg(not(feature = "swap"))]
    if flags & MMUFlags::VALID.bits() != 0 {
        return Ok(address);
    }
    #[cfg(feature = "swap")]
    if (flags & MMUFlags::VALID.bits() != 0) && (flags & MMUFlags::P.bits() == 0) {
        return Ok(address);
    }

    // If the flags are nonzero, but the "Valid" bit is not 1 and
    // the page isn't shared, then this is a reserved page. Allocate
    // a real page to back it and resume execution.
    if (flags & MMUFlags::S.bits()) != 0 {
        #[cfg(feature = "esp32s31")]
        return Err(xous_kernel::Error::BadAddress);
    }

    #[cfg(not(feature = "swap"))]
    let new_page = MemoryManager::with_mut(|mm| {
        mm.alloc_page(crate::arch::process::current_pid()).expect("Couldn't allocate new page")
    });
    #[cfg(feature = "swap")]
    let new_page = MemoryManager::with_mut(|mm| {
        mm.alloc_page_oomable(crate::arch::process::current_pid(), Some(virt))
            .expect("Couldn't allocate new page")
    });

    let ppn1 = (new_page >> 22) & ((1 << 12) - 1);
    let ppn0 = (new_page >> 12) & ((1 << 10) - 1);
    unsafe {
        #[cfg(feature = "swap")]
        if flags & MMUFlags::P.bits() != 0 {
            // page is swapped; fill page, map and return
            crate::swap::Swap::with_mut(|s| {
                s.swap_reentrant_syscall(xous_kernel::SysCall::SwapOp(
                    crate::swap::SwapAbi::RetrievePage as usize,
                    virt,
                    new_page,
                    0,
                    0,
                    0,
                    0,
                ))
            });
            *entry =
                (ppn1 << 20) | (ppn0 << 10) | ((flags & !MMUFlags::P.bits()) | crate::arch::mem::FLG_VALID);
            #[cfg(feature = "debug-swap")]
            if flags & MMUFlags::S.bits() != 0 {
                println!(
                    "ensure_page_exists_inner(): fetched a page with S bit set. new entry: {:x} prev entry: {:x}",
                    *entry, current_entry
                );
            }
            flush_pte_of(virt);
            return Ok(new_page);
        } else {
            // page is reserved: simply zero it out
            // Map the page to our process
            *entry =
                (ppn1 << 20) | (ppn0 << 10) | (flags | FLG_VALID /* valid */ | FLG_D /* D */ | FLG_A/* A */);
            flush_pte_of(virt);
            zeropage(virt as *mut u32);
        }

        #[cfg(not(feature = "swap"))]
        {
            // Supervisor-only while we zero it: `flags` is inherited from the
            // previous entry and the loader's identity entries carry USER, so
            // passing it through unchanged makes this a U page - an S-mode write
            // to it faults on this core (no working mstatus.SUM path), which is
            // what the repeated StorePageFault at the freshly installed PTE was.
            // The userspace install below re-adds FLG_U.
            *entry = (ppn1 << 20)
                | (ppn0 << 10)
                | ((flags & !FLG_U) | FLG_VALID /* valid */ | FLG_D /* D */ | FLG_A /* A */);
            flush_pte_of(virt);
            // Bring-up trace: the zeroing store faults if the inherited `flags`
            // already carry the user bit - this core gives S-mode no working
            // mstatus.SUM path for writes to U pages, so the "zero it before
            // handing it to userspace" window has to be supervisor-only.
            // Gated: unconditional, this println interleaves with log-server
            // UART output as binary junk (two writers, no lock) and 600+
            // demand-page prints per typing session bury the console.
            #[cfg(feature = "esp32s31-mapmem-debug")]
            println!(
                "PEX virt {:08x} page {:08x} entry {:08x}",
                virt,
                new_page,
                entry.read_volatile()
            );
            // Zero-out the page
            zeropage(virt as *mut u32);
        }

        // Move the page into userspace
        *entry = (ppn1 << 20)
            | (ppn0 << 10)
            | (flags | FLG_VALID /* valid */ | FLG_U /* USER */ | FLG_D /* D */ | FLG_A/* A */);
        flush_pte_of(virt);
    };

    Ok(new_page)
}

/// Determine whether a virtual address has been mapped
pub fn address_available(virt: usize) -> bool {
    if let Err(e) = virt_to_phys(virt) {
        // If the value is a `BadAddress`, then that means that address is not valid
        // and is therefore available
        e == xous_kernel::Error::BadAddress
    } else {
        // If the address is not an error, then it is not available and shouldn't be used.
        false
    }
}

/// Get the `MemoryFlags` for the requested virtual address. The address must
/// be valid and page-aligned, and must not be Shared.
///
/// # Returns
///
/// * **None**: The page is not valid or is shared
/// * **Some(MemoryFlags)**: The translated sharing permissions of the given flags
pub fn page_flags(virt: usize) -> Option<MemoryFlags> {
    let vpn1 = (virt >> 22) & ((1 << 10) - 1);
    let vpn0 = (virt >> 12) & ((1 << 10) - 1);

    // The root (l1) pagetable is defined to be mapped into our virtual
    // address space at this address.
    let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
    let l1_pt = &mut l1_pt.entries;

    // Subsequent pagetables are defined as being mapped starting at
    // offset 0x0020_0004, so 4 must be added to the ppn1 value.
    let l0pt_virt = PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE;
    // ESP32-S31: bypass the stale window when the L0 is kernel-reachable;
    #[cfg(feature = "esp32s31")]
    #[cfg(feature = "esp32s31")]
    unsafe { fix_window_slot(vpn1) };
    let l0_pt = &mut unsafe { &mut (*(l0pt_virt as *mut LeafPageTable)) };

    // If the level 1 pagetable doesn't exist, then this address is invalid
    if l1_pt[vpn1] & MMUFlags::VALID.bits() == 0 {
        return None;
    }

    let mmu_flags = l0_pt.entries[vpn0];

    // If the page is "Valid" but shared, issue a sharing violation
    if mmu_flags & MMUFlags::S.bits() != 0 {
        return None;
    }

    let mut return_flags = MemoryFlags::empty();

    if mmu_flags & MMUFlags::R.bits() != 0 {
        return_flags = return_flags | MemoryFlags::R;
    }

    if mmu_flags & MMUFlags::W.bits() != 0 {
        return_flags = return_flags | MemoryFlags::W;
    }

    if mmu_flags & MMUFlags::X.bits() != 0 {
        return_flags = return_flags | MemoryFlags::X;
    }

    if return_flags.is_empty() { None } else { Some(return_flags) }
}

pub fn update_page_flags(virt: usize, flags: MemoryFlags) -> Result<(), xous_kernel::Error> {
    // The resulting flags must actually be valid
    if (flags & (MemoryFlags::R | MemoryFlags::W | MemoryFlags::X)).is_empty() {
        return Err(xous_kernel::Error::MemoryInUse);
    }

    let vpn1 = (virt >> 22) & ((1 << 10) - 1);
    let vpn0 = (virt >> 12) & ((1 << 10) - 1);

    // The root (l1) pagetable is defined to be mapped into our virtual
    // address space at this address.
    let l1_pt = unsafe { &mut (*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
    let l1_pt = &mut l1_pt.entries;

    // Subsequent pagetables are defined as being mapped starting at
    // offset 0x0020_0004, so 4 must be added to the ppn1 value.
    let l0pt_virt = PAGE_TABLE_OFFSET + vpn1 * PAGE_SIZE;
    #[cfg(feature = "esp32s31")]
    unsafe { fix_window_slot(vpn1) };
    let l0_pt = &mut unsafe { &mut (*(l0pt_virt as *mut LeafPageTable)) };

    // If the level 1 pagetable doesn't exist, then this address is invalid
    if l1_pt[vpn1] & MMUFlags::VALID.bits() == 0 {
        return Err(xous_kernel::Error::OutOfMemory);
    }

    let mut mmu_flags = l0_pt.entries[vpn0];

    // If the page is "Valid" but shared, issue a sharing violation
    if mmu_flags & MMUFlags::S.bits() != 0 {
        return Err(xous_kernel::Error::ShareViolation);
    }

    // Strip the flags as requested
    if (flags & MemoryFlags::X).is_empty() {
        if mmu_flags & MMUFlags::X.bits() != 0 {
            mmu_flags = mmu_flags & !MMUFlags::X.bits();
        }
    } else if mmu_flags & MMUFlags::X.bits() == 0 {
        // Ensure we're not adding flags back
        return Err(xous_kernel::Error::ShareViolation);
    }

    // Strip the flags as requested
    if (flags & MemoryFlags::R).is_empty() {
        if mmu_flags & MMUFlags::R.bits() != 0 {
            mmu_flags = mmu_flags & !MMUFlags::R.bits();
        }
    } else if mmu_flags & MMUFlags::R.bits() == 0 {
        // Ensure we're not adding flags back
        return Err(xous_kernel::Error::ShareViolation);
    }

    // Strip the flags as requested
    if (flags & MemoryFlags::W).is_empty() {
        if mmu_flags & MMUFlags::W.bits() != 0 {
            mmu_flags = mmu_flags & !MMUFlags::W.bits();
        }
    } else if mmu_flags & MMUFlags::W.bits() == 0 {
        // Ensure we're not adding flags back
        return Err(xous_kernel::Error::ShareViolation);
    }

    // Update the MMU
    l0_pt.entries[vpn0] = mmu_flags;
    #[cfg(feature = "esp32s31")]
    unsafe { flush_pte_of(virt) };

    Ok(())
}

#[cfg(feature = "swap")]
/// Takes in the target PID and virtual address to evict. Performs the unmapping, release from
/// the target, and re-mapping into the swapper's memory space. Returns a pointer to the
/// data in the swapper's virtual memory space
pub fn evict_page_inner(target_pid: PID, vaddr: usize) -> Result<usize, xous_kernel::Error> {
    use crate::services::SystemServices;
    SystemServices::with(|system_services| {
        // swap to the target memory space
        let target_map = system_services.get_process(target_pid).unwrap().mapping;
        target_map.activate().unwrap();

        // get the PTE in the target memory space
        let entry = match pagetable_entry(vaddr as usize) {
            Ok(addr) => addr,
            Err(e) => {
                #[cfg(feature = "debug-swap")]
                {
                    crate::arch::mem::MemoryMapping::current().print_map();
                    let vpn1 = (vaddr >> 22) & ((1 << 10) - 1);
                    let l1_pt = unsafe { &(*(PAGE_TABLE_ROOT_OFFSET as *mut RootPageTable)) };
                    let l1_pte = l1_pt.entries[vpn1];
                    println!(
                        "evict_page_inner() PTE lookup error. vaddr in PID{}: {:x}, bad l1 pte: {:x}, err {:?}",
                        target_pid.get(),
                        vaddr,
                        l1_pte,
                        e
                    );
                }
                let swapper_pid = PID::new(xous_kernel::SWAPPER_PID).unwrap();
                let swapper_map = system_services.get_process(swapper_pid).unwrap().mapping;
                swapper_map.activate()?;
                return Err(e);
            }
        };
        let target_pte = unsafe { entry.read_volatile() };
        let target_paddr = (target_pte >> 10) << 12;

        #[cfg(feature = "debug-swap-verbose")]
        println!(
            "-- evict[{}]: {:08x} -> {:08x} (flags: {:?}), count {}",
            target_pid.get(),
            vaddr,
            target_paddr,
            MMUFlags::from_bits(target_pte & 0x3ff).unwrap(),
            unsafe { MemoryManager::with(|mm| mm.get_timestamp(target_paddr)) }
        );

        // mark the page as "touched" even if the eviction checks fail: the page is definitely not LRU if
        // it's not swappable.
        MemoryManager::with(|mm| mm.touch(target_paddr));

        // sanity check
        if (target_pte & MMUFlags::VALID.bits() == 0) || (target_pte & MMUFlags::P.bits() != 0) {
            // return us to the swapper PID -- this call can only originate in the swapper
            #[cfg(feature = "debug-swap")]
            {
                // crate::arch::mem::MemoryMapping::current().print_map();
                println!(
                    "evict_page_inner() failed sanity check. PTE: {:x?} paddr: {:x} vaddr in PID{}: {:x}",
                    target_pte,
                    target_paddr,
                    target_pid.get(),
                    vaddr
                );
            }
            let swapper_pid = PID::new(xous_kernel::SWAPPER_PID).unwrap();
            let swapper_map = system_services.get_process(swapper_pid).unwrap().mapping;
            swapper_map.activate()?;
            return Err(xous_kernel::Error::BadAddress);
        }
        // don't allow swapping of kernel pages
        if target_pte & MMUFlags::USER.bits() == 0 {
            let swapper_pid = PID::new(xous_kernel::SWAPPER_PID).unwrap();
            let swapper_map = system_services.get_process(swapper_pid).unwrap().mapping;
            swapper_map.activate()?;
            return Err(xous_kernel::Error::AccessDenied);
        }
        if target_pte & MMUFlags::S.bits() != 0 {
            let swapper_pid = PID::new(xous_kernel::SWAPPER_PID).unwrap();
            let swapper_map = system_services.get_process(swapper_pid).unwrap().mapping;
            swapper_map.activate()?;
            return Err(xous_kernel::Error::ShareViolation);
        }

        // clear the valid bit, mark as swapped, preserve all other flags, remove physical address
        let new_pte = (target_pte & !MMUFlags::VALID.bits() & 0x3FFusize) | MMUFlags::P.bits();
        unsafe { entry.write_volatile(new_pte) };

        // switch into the swapper memory space
        let swapper_pid = PID::new(xous_kernel::SWAPPER_PID).unwrap();
        let swapper_map = system_services.get_process(swapper_pid).unwrap().mapping;
        swapper_map.activate()?;
        let payload_virt = MemoryManager::with_mut(|mm| {
            let payload_virt = mm
                .find_virtual_address(core::ptr::null_mut(), PAGE_SIZE, xous_kernel::MemoryType::Messages)
                .expect("couldn't find virtual address in swapper space for target page")
                as usize;
            let _result = map_page_inner(
                mm,
                swapper_pid,
                target_paddr,
                payload_virt,
                MemoryFlags::R | MemoryFlags::W, // write flag needed because encryption is in-place
                true,
            );
            payload_virt
        });
        Ok(payload_virt)
    })
}

#[cfg(feature = "swap")]
pub fn map_page_to_swapper(paddr: usize) -> Result<usize, xous_kernel::Error> {
    use crate::services::SystemServices;
    SystemServices::with(|system_services| {
        let swapper_pid = PID::new(xous_kernel::SWAPPER_PID).unwrap();
        // swap to the swapper space
        let swapper_map = system_services.get_process(swapper_pid).unwrap().mapping;
        swapper_map.activate()?;

        let payload_virt = MemoryManager::with_mut(|mm| {
            let payload_virt = mm
                .find_virtual_address(core::ptr::null_mut(), PAGE_SIZE, xous_kernel::MemoryType::Messages)
                .expect("couldn't find virtual address in swapper space for target page")
                as usize;
            let _result =
                map_page_inner(mm, swapper_pid, paddr, payload_virt, MemoryFlags::R | MemoryFlags::W, true);
            payload_virt
        });
        Ok(payload_virt)
    })
}
