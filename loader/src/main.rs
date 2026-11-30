#![cfg_attr(not(test), no_main)]
#![cfg_attr(not(test), no_std)]

// Vex-II porting notes:
//
// Vex-II is currently supported as a "testing" stub. Compatibility to Vex-I is maintained
// through the "legacy-int" shim, which implements Vex-I style litex interrupt handling and
// masking through a CSR.
//
// ** Interrupts **
// The final version of Vex-II will introduce a PLIC. This will sit in between the litex
// interrupt controller and be largely a pass-through in Xous, but is provided so that other
// OSes which assume PLIC can port more easily to the SoC. This means that the stubs in
// kernel/src/arch/riscv/irq.rs (sim_read(), sim_write, sip_read()) will need to be re-written
// to either setup the PLIC and forget it or work the PLIC directly into the handler loop.
// Tasks:
//   -[ ] Add PLIC into Vex-ii implementation
//   -[ ] Refactor kernel/src/arch/riscv/irq.rs to handle this
//
// ** MMU **
// Vex-II includes support for -A and -D flags in the MMU. The current work-around in Xous is
// to simply set A for all R pages, and D for all W pages. Instead, A/D should be cleared
// in the loader, and inside the OS when a page is "read" but "A" is missing, A should be
// set and the read is retried. Likewise, when a page is "written" but "D" is missing,
// "D" should be set and the write retried. This implementation will allow the MMU to skip
// writing pages out to swap that are clean, and to also pick only pages that have not been
// accessed to consider as candidates for swapping out.
// Tasks:
//   -[ ] Remove A/D "on by default" in loader/src/phase2.rs/ProgramDescription/Load() - multiple locations
//   -[ ] Remove A/D "on by default" in kernel/src/arch/riscv/mem.rs/translate_flags()
//   -[ ] Add handler for A/D trap inside
//        kernel/src/arch/riscv/irq.rs/trap_handler/RiscvException::StoragePageFault | LoadPage Fault
//   -[ ] Update swap handler to use the A/D features - not sure exact files, need to research this
//
// ** No curve25519 engine **
// To make space for the Vex-II core the curve25519 engine was gutted. This means there is no signature
// verification in the boot process. For the final Denarius implementation, this won't be a big impact
// because there is crypto hardware there on the SoC, but for Precursor validation model this means a lot
// of the L1 bootloader is stubbed out, and some stub code is put into the loader to "fake" the items
// now missing due to this omission. These are clearly delineated with a "vexii-test" fetaure flag.
//
// ** Clocking differences & TRNG **
// Vex-II on Precursor runs at 50MHz. This means that all of the other dependent clocks also have
// to down-clock. This breaks XADC and causes the TrngManager to fail test. Since this is a temporary
// config, the SoC bypasses the self-test and just causes the system to run in a more or less deterministic
// mode of operation. The TRNG will come from a different source on Denarius.
//
// ** Cache flush **
// Vex-II implements cmo.flush instructions. This means that the flush routine inside SPINOR needs
// to be handled differently: flushes need to address a specific address to flush.
//   -[ ] services/spinor/src/lib.rs/Spinor/patch() has multiple locations where the API is modified
//        to allow a specific virtual address to be pushed back to the flush routine.
//
// ** AES **
// Vex-II implements compliant AES instructions to the -Zkn standards (unlike Vex-I).
// The AES library has flags that recognize the "vexii-testing" feature, and implements acceleration
// for AES-256 (but falls back to software for AES-128). This will need to be revisited regardless
// for the bao1x/bao1x bring-up.
//
// ** Testing features **
//   -[ ] libs/precursor/hal/src/board/precursors.rs - PDDB_LEN is shortened for vexii-test target

extern crate alloc;

#[macro_use]
mod args;
use args::{KernelArgument, KernelArguments};
#[cfg(feature = "bao1x")]
use bao1x_api::UUID;

#[cfg_attr(feature = "atsama5d27", path = "platform/atsama5d27/debug.rs")]
mod debug;
mod fonts;
#[cfg(all(feature = "secboot", not(feature = "vexii-test")))]
mod secboot;

#[cfg_attr(feature = "atsama5d27", path = "platform/atsama5d27/asm.rs")]
mod asm;
mod bootconfig;
#[cfg_attr(feature = "atsama5d27", path = "platform/atsama5d27/consts.rs")]
mod consts;
mod env;
mod minielf;
#[cfg(feature = "resume")]
mod murmur3;
mod phase1;
mod phase2;
mod platform;
#[cfg(feature = "swap")]
pub mod swap;

#[cfg(feature = "bao1x")]
use core::convert::TryInto;
use core::{mem, ptr, slice};

use asm::*;
#[cfg(feature = "bao1x")]
use bao1x_hal::board::{BOOKEND_END, BOOKEND_START};
use bootconfig::BootConfig;
use consts::*;
pub use loader::*;
use minielf::*;
use phase1::{InitialProcess, phase_1};
use phase2::{ProgramDescription, phase_2};
#[cfg(feature = "swap")]
use platform::SwapHal;

const WORD_SIZE: usize = mem::size_of::<usize>();
pub const SIGBLOCK_SIZE: usize = 0x1000;
const STACK_PAGE_COUNT: usize = 8;

const VDBG: bool = false; // verbose debug (off: the dumps cost ~10 s at 115200 and
                          // overflow the UART FIFO, dropping the kernel's trace marks)
const VVDBG: bool = false; // very verbose debug
const SDBG: bool = false; // swap debug

#[cfg(test)]
mod test;

// Bao1x needs a heap because the signature checking code assumes its availability.
// However the heap promises not to allocate any objects that are needed by the kernel,
// so we stick it in a region in low RAM, just about the statics, and restrict it to
// just 4k in size. Note that maybe we should strive to avoid the loader from allocating
// into these regions - but actually, later in the loader, we should avoid using the heaps
// and most data is done with, and it's nice to be able to reclaim these pages, so we
// somewhat dangerously tell the loader to go ahead and allocate over this region by
// telling it has the whole rest of SRAM to stick initial process pages in.
#[global_allocator]
static ALLOCATOR: linked_list_allocator::LockedHeap = linked_list_allocator::LockedHeap::empty();
// heap start is selected by looking at the total reserved .data + .bss region in the compiled loader.
// it hovers at 0x5000 unless I start adding lots of statics to the loader (which there are not).
pub const HEAP_OFFSET: usize = 0x5000;
// just a small heap, big enough for us to use alloc to simplify argument processing
pub const HEAP_LEN: usize = 0x1000;

#[repr(C)]
pub struct MemoryRegionExtra {
    start: u32,
    length: u32,
    name: u32,
    padding: u32,
}

/// A single RISC-V page table entry.  In order to resolve an address,
/// we need two entries: the top level, followed by the lower level.
#[repr(C)]
pub struct PageTable {
    entries: [usize; PAGE_SIZE / WORD_SIZE],
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum IniType {
    // RAM
    IniE,
    // XIP
    IniF,
    // Swap
    IniS,
}

/// Entrypoint
/// This makes the program self-sufficient by setting up memory page assignment
/// and copying the arguments to RAM.
/// Assume the bootloader has already set up the stack to point to the end of RAM.
///
/// # Safety
///
/// This function is safe to call exactly once.
#[export_name = "rust_entry"]
pub unsafe extern "C" fn rust_entry(signed_buffer: *const usize, signature: u32) -> ! {
    let perclk_freq = crate::platform::early_init(); // sets up PLLs so we're not running at 16MHz...
    #[cfg(feature = "esp32s31")]
    unsafe {
        // The ROM maps only the boot portion of flash. Images larger than
        // 4 MiB otherwise read stale/invalid data through the unmapped upper
        // XIP entries, so the kernel copy itself is corrupt before the final
        // cache maintenance can help. Establish a linear 16 MiB map using
        // 64 KiB entries (valid = bit 12, flash target = 0), then invalidate
        // both cache sides before parsing tags or copying text.
        let mmu_power = 0x2050_0384usize as *mut u32;
        mmu_power.write_volatile((mmu_power.read_volatile() & !(0x3 << 3)) | (0x2 << 3));
        for entry in 0..256u32 {
            (0x2050_0380usize as *mut u32).write_volatile(entry);
            (0x2050_037cusize as *mut u32).write_volatile(entry | (1 << 12));
        }
        let inv_all: unsafe extern "C" fn(u32) = core::mem::transmute(0x2F80_05F8usize);
        inv_all(0x13); // CACHE_MAP_L1_ALL
    }
    // need to make this "official" for bao1x, the feature flag combo below works around some simulation
    // config conflicts.
    #[cfg(all(feature = "verilator-only", not(feature = "bao1x-mpw")))]
    platform::coreuser_config();

    // initially validate the whole image on disk (including kernel args)
    // kernel args must be validated because tampering with them can change critical assumptions about
    // how data is loaded into memory
    #[cfg(all(feature = "secboot", not(feature = "vexii-test")))]
    let mut fs_prehash = [0u8; 64];
    #[cfg(not(all(feature = "secboot", not(feature = "vexii-test"))))]
    let fs_prehash = [0u8; 64];
    #[cfg(all(feature = "secboot", not(feature = "vexii-test")))]
    if !secboot::validate_xous_img(signed_buffer as *const u32, &mut fs_prehash) {
        loop {}
    };

    #[cfg(all(feature = "vexii-test", not(feature = "verilator-only")))]
    {
        // fake the prehash
        use ed25519_dalek_loader::Digest;
        #[repr(C)]
        struct SignatureInFlash {
            pub version: u32,
            pub signed_len: u32,
            pub signature: [u8; 64],
        }
        let sig_ptr = signed_buffer as *const SignatureInFlash;
        let sig: &SignatureInFlash = unsafe { sig_ptr.as_ref().unwrap() };
        let signed_len = sig.signed_len;
        let image: &[u8] = unsafe {
            core::slice::from_raw_parts(
                (signed_buffer as usize + SIGBLOCK_SIZE) as *const u8,
                signed_len as usize,
            )
        };
        let mut h: sha2_loader::Sha512 = sha2_loader::Sha512::new();
        h.update(&image);
        let prehash = h.finalize();
        fs_prehash.copy_from_slice(prehash.as_slice());

        // ensure the crypto unit is on - necessary for TRNG to operate
        let mut power = utralib::CSR::new(utralib::utra::power::HW_POWER_BASE as *mut u32);
        power.rmwf(utralib::utra::power::POWER_CRYPTO_ON, 1);
        let mut trng = utralib::CSR::new(utralib::utra::trng_server::HW_TRNG_SERVER_BASE as *mut u32);
        trng.wo(utralib::utra::trng_server::CONTROL, 0x5); // disable avalanche generator

        // debug output on TRNG unit.
        println!(
            "trng: cha/{:x} dat/{:x} sta/{:x}",
            trng.r(utralib::utra::trng_server::CHACHA),
            trng.r(utralib::utra::trng_server::DATA),
            trng.r(utralib::utra::trng_server::STATUS)
        );
        let trngk = utralib::utra::trng_kernel::HW_TRNG_KERNEL_BASE as *const u32;
        for i in 0..utralib::utra::trng_kernel::TRNG_KERNEL_NUMREGS {
            println!("trngk{}: {:x}", i, trngk.add(i).read_volatile())
        }
        let trngs = utralib::utra::trng_server::HW_TRNG_SERVER_BASE as *const u32;
        for i in 0..utralib::utra::trng_server::TRNG_SERVER_NUMREGS {
            println!("trngs{}: {:x}", i, trngs.add(i).read_volatile())
        }

        // allow cache flushes to be initiated from supervisor and userspace
        // I guess this creates a potential sidechannel, but we're not a multitenant
        // threat model - if someone is running code on the SoC that can trigger
        // cache flushes to exfil data, we've got bigger problems...?
        core::arch::asm!(
            "li   t0, 0x30 | 0x40", // XENVCFG_CBIE_OK | XENVCFG_CBCFE_OK
            "csrw 0x30a, t0", // allow supervisor
            "csrw 0x10a, t0", // allow user
            out("t0") _, // clobber t0
        );
    }

    // Initialize the allocator with heap memory range. The heap memory is "throw-away"
    // so we stick it near the bottom of RAM, with the assumption that the loader process
    // won't smash over it.
    #[cfg(feature = "bao1x")]
    {
        // heap is needed for bao1x-boot because signature depends on it
        let heap_start = utralib::HW_SRAM_MEM + HEAP_OFFSET;
        println!("Setting up heap @ {:x}-{:x}", heap_start, heap_start + HEAP_LEN);
        unsafe {
            ALLOCATOR.lock().init(heap_start as *mut u8, HEAP_LEN);
        }
    }

    #[cfg(feature = "bao1x")]
    let mut csprng = bao1x_hal::hardening::Csprng::new();
    #[cfg(feature = "bao1x")]
    csprng.random_delay();
    #[cfg(feature = "bao1x")]
    // it's security-important to ensure we're running off the PLL
    bao1x_hal::hardening::check_pll();

    // Run kernel image validation now that the heap is set up.
    #[cfg(feature = "bao1x")]
    let detached_app = {
        use bao1x_api::{
            HardenedBool, PARANOID_MODE, PARANOID_MODE_DUPE, bollard, pubkeys::LOADER_TO_KERNEL,
        };
        use bao1x_hal::{ERASE_VALUE, buram::ERASURE_PROOF_RANGE_BYTES};

        let owc = bao1x_hal::acram::OneWayCounter::new();
        let backup = bao1x_hal::buram::BackupManager::new();
        let (paranoid1, paranoid2) = owc.hardened_get2(PARANOID_MODE, PARANOID_MODE_DUPE).unwrap();
        let (dev_mode1, dev_mode2) = owc.hardened_get(bao1x_api::DEVELOPER_MODE).unwrap();
        let (init1, init2) = owc.hardened_get(bao1x_api::IN_SYSTEM_BOOT_SETUP_DONE).unwrap();
        csprng.random_delay();
        bollard!(bao1x_hal::sigcheck::die_no_std, 4);
        // validate using the bao1x signature scheme
        match bao1x_hal::sigcheck::validate_image(
            LOADER_TO_KERNEL,
            None,
            Some(&mut csprng),
            HardenedBool::FALSE,
        ) {
            Ok((key, key_inv, tag, _target, pq_tag)) => {
                if paranoid1 == 0 && paranoid2 == 0 {
                    let tag_owned;
                    // only print if not in paranoid mode; the DUART output can be used to align a glitch
                    println!(
                        "*** Kernel signature check by key @ {}/{}({}) pq {} OK ***",
                        key,
                        !key_inv,
                        core::str::from_utf8(&tag).unwrap_or("invalid tag"),
                        if let Some(tag) = pq_tag {
                            tag_owned = tag;
                            core::str::from_utf8(&tag_owned).unwrap_or("invalid tag")
                        } else {
                            "No PQ sig"
                        }
                    );
                }
                if key != !key_inv {
                    bao1x_hal::sigcheck::die_no_std();
                }
                // we can't erase keys in the loader, because the keys have already been locked
                // out at this point. Thus, ensure that the system is already in developer mode.
                csprng.random_delay();
                // k is just a nominal slot number. If either match, assume we are dealing with a
                // developer image.
                csprng.random_delay();
                bollard!(bao1x_hal::sigcheck::die_no_std, 4);
                // this has to gate on keys being initialized, because without key setup nothing gets erased
                if tag == *bao1x_api::pubkeys::KEYSLOT_INITIAL_TAGS[bao1x_api::pubkeys::DEVELOPER_KEY_SLOT]
                    || key == bao1x_api::pubkeys::DEVELOPER_KEY_SLOT
                    || pq_tag
                        == Some(
                            *bao1x_api::pubkeys::KEYSLOT_INITIAL_TAGS[bao1x_api::pubkeys::DEVELOPER_KEY_SLOT],
                        )
                {
                    csprng.random_delay();
                    let erase_proof: &[u8; 32] =
                        backup.get_slice(ERASURE_PROOF_RANGE_BYTES).try_into().unwrap();
                    if dev_mode1 == 0 || (erase_proof != &[ERASE_VALUE; 32]) && (init1 != 0) {
                        if paranoid1 == 0 && paranoid2 == 0 {
                            println!("{}LOADER.KERNDIE,{}", BOOKEND_START, BOOKEND_END);
                            println!("Kernel is devkey signed, but system is not in developer mode. Dying!");
                        }
                        bao1x_hal::sigcheck::die_no_std();
                    } else {
                        // don't print anything on the first check, so a double-glitch is harder
                    }
                }
                csprng.random_delay();
                // this consumes dev_mode2 & !k2 - the alternate version - preventing the check from being
                // optimized out
                bollard!(bao1x_hal::sigcheck::die_no_std, 4);
                if !key_inv == bao1x_api::pubkeys::DEVELOPER_KEY_SLOT {
                    csprng.random_delay();
                    let erase_proof: &[u8; 32] =
                        backup.get_slice(ERASURE_PROOF_RANGE_BYTES).try_into().unwrap();
                    if dev_mode2 == 0 || (erase_proof != &[ERASE_VALUE; 32] && (init2 != 0)) {
                        if paranoid1 == 0 && paranoid2 == 0 {
                            println!("{}LOADER.KERNDIE,{}", BOOKEND_START, BOOKEND_END);
                            println!("Kernel is devkey signed, but system is not in developer mode. Dying!");
                        }
                        bao1x_hal::sigcheck::die_no_std();
                    } else {
                        println!("{}LOADER.KERNDEV,{}", BOOKEND_START, BOOKEND_END);
                        println!("Developer key detected on kernel. Proceeding in developer mode!");
                    }
                }
                bollard!(bao1x_hal::sigcheck::die_no_std, 4);
                // Why no further hardening / duplicate sig check:
                //   - At this point, we're locked out of erasing keys anyways. If the adversary can get us to
                //     run dev keys signed code at this point, we have limited options to do reactive
                //     security.
                //   - The "prize" thus for the adversary at this point is to glitch the kernel or keystore
                //     directly. Need to think through the ramifications of e.g. ASID setting and how to
                //     harden that. There is no TOCTOU on the sig check versus code run because the keystore
                //     is always implemented in XIP code.
                //   - A duplicate sig check would be pretty expensive because the kernel is not small
            }
            Err(e) => {
                println!("Kernel failed signature check. Dying: {:?}", e);
                println!("{}LOADER.KERNFAIL,{}", BOOKEND_START, BOOKEND_END);
                bao1x_hal::sigcheck::die_no_std();
            }
        }

        if owc.get_decoded::<bao1x_api::BoardTypeCoding>().expect("Board type coding error")
            == bao1x_api::BoardTypeCoding::Dabao
        {
            use bao1x_api::pubkeys::LOADER_TO_DETACHED_APP;

            csprng.random_delay();
            match bao1x_hal::sigcheck::validate_image(
                LOADER_TO_DETACHED_APP,
                None,
                Some(&mut csprng),
                HardenedBool::FALSE,
            ) {
                Ok((key, key_inv, tag, _target, pq_tag)) => {
                    if paranoid1 == 0 && paranoid2 == 0 {
                        let tag_owned;
                        println!(
                            "*** Detached app signature check by key @ {}/{}({}) pq {} OK ***",
                            key,
                            !key_inv,
                            core::str::from_utf8(&tag).unwrap_or("invalid tag"),
                            if let Some(tag) = pq_tag {
                                tag_owned = tag;
                                core::str::from_utf8(&tag_owned).unwrap_or("invalid tag")
                            } else {
                                "No PQ sig"
                            }
                        );
                    }
                    // k is just a nominal slot number. If either match, assume we are dealing with a
                    // developer image.
                    if key != !key_inv {
                        bao1x_hal::sigcheck::die_no_std();
                    }
                    csprng.random_delay();
                    bollard!(bao1x_hal::sigcheck::die_no_std, 4);
                    if (tag
                        == *bao1x_api::pubkeys::KEYSLOT_INITIAL_TAGS[bao1x_api::pubkeys::DEVELOPER_KEY_SLOT]
                        || key == bao1x_api::pubkeys::DEVELOPER_KEY_SLOT
                        || pq_tag
                            == Some(
                                *bao1x_api::pubkeys::KEYSLOT_INITIAL_TAGS
                                    [bao1x_api::pubkeys::DEVELOPER_KEY_SLOT],
                            ))
                        && (init1 != 0)
                    {
                        let erase_proof: &[u8; 32] =
                            backup.get_slice(ERASURE_PROOF_RANGE_BYTES).try_into().unwrap();
                        // we can't erase keys in the loader, because the keys have already been locked
                        // out at this point. Thus, ensure that the system is already in developer mode.
                        if dev_mode1 == 0 || erase_proof != &[ERASE_VALUE; 32] {
                            if paranoid1 == 0 && paranoid2 == 0 {
                                println!("{}LOADER.APPDIE,{}", BOOKEND_START, BOOKEND_END);
                                println!(
                                    "Detached app is devkey signed, but system is not in developer mode. Dying!"
                                );
                            }
                            bao1x_hal::sigcheck::die_no_std();
                        } else {
                            println!("{}LOADER.APPDEV,{}", BOOKEND_START, BOOKEND_END);
                            println!("Developer key detected on detached app. Proceeding in developer mode!");
                        }
                    }
                    csprng.random_delay();
                    bollard!(bao1x_hal::sigcheck::die_no_std, 4);
                    if (!key_inv == bao1x_api::pubkeys::DEVELOPER_KEY_SLOT) && (init2 != 0) {
                        let erase_proof: &[u8; 32] =
                            backup.get_slice(ERASURE_PROOF_RANGE_BYTES).try_into().unwrap();
                        if dev_mode2 == 0 || erase_proof != &[ERASE_VALUE; 32] {
                            if paranoid1 == 0 && paranoid2 == 0 {
                                println!("{}LOADER.APPDIE,{}", BOOKEND_START, BOOKEND_END);
                                println!(
                                    "Detached app is devkey signed, but system is not in developer mode. Dying!"
                                );
                            }
                            bao1x_hal::sigcheck::die_no_std();
                        } else {
                            println!("{}LOADER.APPDEV,{}", BOOKEND_START, BOOKEND_END);
                            println!("Developer key detected on detached app. Proceeding in developer mode!");
                        }
                    }

                    // Why no further hardening - in theory, it's pretty "safe" to run developer
                    // images at this point, because kernel isolation should be protecting the keys.
                    true
                }
                Err(_e) => {
                    println!("{}LOADER.APPFAIL,{}", BOOKEND_START, BOOKEND_END);
                    println!("No valid detached app found");
                    false
                }
            }
        } else {
            // no detached apps on other boards
            false
        }
    };

    #[cfg(feature = "bao1x")]
    {
        csprng.random_delay();
        bao1x_hal::hardening::check_pll();
        // Follow up the mesh check in loader - it takes 100ms or so for the mesh to settle, we can't afford
        // to wait that long in boot1.
        let one_way = bao1x_hal::acram::OneWayCounter::new();
        bao1x_hal::hardening::mesh_check_and_react(&mut csprng, &one_way);
    }

    #[cfg(not(feature = "bao1x"))]
    let detached_app = false;

    // the kernel arg buffer is SIG_BLOCK_SIZE into the signed region
    #[cfg(not(feature = "bao1x"))]
    let signature_size = SIGBLOCK_SIZE;
    #[cfg(feature = "bao1x")]
    let signature_size = bao1x_api::signatures::SIGBLOCK_LEN;
    let arg_buffer = (signed_buffer as u32 + signature_size as u32) as *const usize;
    println!("arg_buffer: {:x}", arg_buffer as usize);

    // perhaps later on in these sequences, individual sub-images may be validated
    // against sub-signatures; or the images may need to be re-validated after loading
    // into RAM, if we have concerns about RAM glitching as an attack surface (I don't think we do...).
    // But for now, the basic "validate everything as a blob" is perhaps good enough to
    // armor code-at-rest against front-line patching attacks.
    let kab = KernelArguments::new(arg_buffer);
    println!("loader: args parsed, base {:x}", kab.base as usize);
    boot_sequence(kab, signature, fs_prehash, perclk_freq, detached_app);
}

fn boot_sequence(
    args: KernelArguments,
    _signature: u32,
    fs_prehash: [u8; 64],
    _perclk_freq: u32,
    detached_app: bool,
) -> ! {
    #[cfg(feature = "board-baosec")]
    let mut iox = bao1x_hal::iox::Iox::new(utralib::utra::iox::HW_IOX_BASE as *mut u32);
    #[cfg(feature = "board-baosec")]
    let mut udma_global = bao1x_hal::udma::GlobalConfig::new();
    #[cfg(feature = "board-baosec")]
    let mut oled = crate::platform::oled_init(&mut iox, &mut udma_global, _perclk_freq);
    #[cfg(feature = "board-baosec")]
    crate::platform::progress_bar(&mut oled, 0);

    // Store the initial boot config on the stack.  We don't know
    // where in heap this memory will go.
    #[allow(clippy::cast_ptr_alignment)] // This test only works on 32-bit systems
    let mut cfg = BootConfig { base_addr: args.base as *const usize, args, ..Default::default() };
    println!("loader: boot config made");
    #[cfg(feature = "esp32s31")]
    unsafe {
        // HP-SRAM UNCACHED (0xc) during CONSTRUCTION: phase1/phase2 and
        // the main.rs handoff block (root B entries, stub, S-handler,
        // diag) then store STRAIGHT to RAM - no cache line, no writeback
        // dependency, JTAG-verifiable - which is the only deterministic
        // way to get tables to the non-snooping walker (the cc
        // controller's busy bit flaps 'w'/'x' between boots even with
        // the vendor fences, and a stuck pass leaves stale root bytes
        // -> silent entry-fetch faults).  start_kernel step7 later
        // FLIPS pma_cfg14 to 0xe (cached) before 'M'/mret so S-mode
        // I-cache fills work - and by then nothing dirty remains in
        // HP-SRAM (the late asm stash write is diagnostics-only).
        core::arch::asm!(
            "csrw 0xbce, zero",           // pma_cfg14 = off
            "li   t0, 0x0bc0ffff",
            "csrw 0xbde, t0",             // pma_addr14 = HP-SRAM NAPOT
            "li   t0, 0xc000001d",
            "csrw 0xbce, t0",             // pma_cfg14 = UNCACHED RWX (build-time)
            "fence iorw, iorw",
            out("t0") _,
        );
        // Debug Assistant (0x2D002000): arm the lockup monitor.  The first
        // exception context lands at +0x78 (cause) +0x7c (tval) +0x80 (iaddr)
        // +0x84 (priv) and SURVIVES an HP CPU reset, so a post-hang reset +
        // re-run of the loader can report exactly what wedged the core.
        const BM: usize = 0x2D00_2000;
        core::ptr::write_volatile(BM as *mut u32, 1 << 12);
        println!(
            "lockup(prev): c1={:#x} tv1={:#x} pc1={:#x} pr1={:#x} c0={:#x} tv0={:#x} pc0={:#x} pr0={:#x} lastpc={:#x}",
            core::ptr::read_volatile((BM + 0x78) as *const u32),
            core::ptr::read_volatile((BM + 0x7c) as *const u32),
            core::ptr::read_volatile((BM + 0x80) as *const u32),
            core::ptr::read_volatile((BM + 0x84) as *const u32),
            core::ptr::read_volatile((BM + 0x68) as *const u32),
            core::ptr::read_volatile((BM + 0x6c) as *const u32),
            core::ptr::read_volatile((BM + 0x70) as *const u32),
            core::ptr::read_volatile((BM + 0x74) as *const u32),
            core::ptr::read_volatile((BM + 0x60) as *const u32),
        );
    }
    #[cfg(feature = "swap")]
    println!("Size of BootConfig: {:x}", core::mem::size_of::<BootConfig>());
    read_initial_config(&mut cfg);
    println!("loader: initial config read");
    #[cfg(feature = "esp32s31")]
    println!("loader: about to start phase_1");

    #[cfg(feature = "swap")]
    {
        cfg.swap_hal = SwapHal::new(&cfg, _perclk_freq);
        read_swap_config(&mut cfg);
    }
    if detached_app {
        read_detached_app_config(&mut cfg);
    }

    // check to see if we are recovering from a clean suspend or not
    #[cfg(feature = "resume")]
    let (clean, was_forced_suspend, susres_pid) = check_resume(&mut cfg);
    #[cfg(not(feature = "resume"))]
    let clean = false;
    if !clean {
        #[cfg(any(feature = "precursor", feature = "renode"))]
        {
            // setup heap so we can make env. It's not set up earlier in precursor environment
            // because it's not safe to smash memory on a resume
            let heap_start = utralib::HW_SRAM_EXT_MEM + HEAP_OFFSET;
            // for precursor, clear this region, as it is only cleared later in the boot process
            let ram_init = utralib::HW_SRAM_EXT_MEM as *mut u32;
            for i in 0..(HEAP_LEN + HEAP_OFFSET) / size_of::<u32>() {
                unsafe { ram_init.add(i).write_volatile(0) };
            }
            println!("Setting up heap @ {:x}-{:x}", heap_start, heap_start + HEAP_LEN);
            unsafe {
                ALLOCATOR.lock().init(heap_start as *mut u8, HEAP_LEN);
            }
        }
        // ESP32-S31 (M1): the loader heap lives in HP SRAM, just above the
        // loader's .bss and below the ROM-reserved top 64 KiB (which holds
        // the XPRIV mailbox + trampoline stack). PSRAM is not initialized
        // until M2; touching the 0x5000_0000 window before then faults.
        #[cfg(feature = "esp32s31")]
        {
            extern "C" {
                static _ebss: u8;
            }
            println!("loader: heap block entry");
            let heap_start = unsafe { ((&_ebss as *const u8) as usize) + 0x1000 } & !0xfff;
            let heap_end = crate::platform::RAM_BASE + crate::platform::RAM_SIZE;
            println!("loader: heap range {:x}..{:x}", heap_start, heap_end);
            assert!(heap_start < heap_end, "loader image does not leave SRAM for the heap");
            println!("loader: heap assert ok");
            println!("loader: acquiring allocator lock");
            let mut guard = ALLOCATOR.lock();
            println!("loader: lock acquired");
            unsafe {
                guard.init(heap_start as *mut u8, heap_end - heap_start);
            }
            println!("loader: heap inited");
            drop(guard);
        }
        // build the environment variables - requires heap
        let mut env_variables = crate::env::EnvVariables::new();
        env_variables.add_var("ROOT_FILESYSTEM_HASH", &crate::env::to_hex_ascii(&fs_prehash));
        println!("loader: env ready");

        #[cfg(feature = "bao1x")]
        {
            let owc = bao1x_hal::acram::OneWayCounter::new();
            let slot_mgr = bao1x_hal::acram::SlotManager::new();
            let sn = bao1x_hal::usb::derive_usb_serial_number(&owc, &slot_mgr);
            env_variables.add_var("PUBLIC_SERIAL", &sn);
            let hex_uuid = hex::encode(slot_mgr.read(&UUID).unwrap());
            env_variables.add_var("UUID", &hex_uuid);
        }

        // cold boot path
        println!("No suspend marker found, doing a cold boot!");
        // The scrub exists to wipe persistent (battery-backed) RAM on targets
        // like Precursor.  ESP32-S31 HP SRAM is volatile and, more to the
        // point, the loader itself lives inside the main RAM window here, so
        // clearing it would wipe the loader's own stack mid-boot.
        #[cfg(not(feature = "esp32s31"))]
        clear_ram(&mut cfg);

        #[cfg(feature = "board-baosec")]
        {
            phase_1(&mut cfg, detached_app, Some(&mut oled));
            phase_2(&mut cfg, env_variables, Some(&mut oled));
            crate::platform::progress_bar(&mut oled, 100);
        }
        #[cfg(not(feature = "board-baosec"))]
        {
            phase_1(&mut cfg, detached_app, None);
            // ESP32-S31: no Cache_WriteBack needed here - the low 4 MiB of
            // the PSRAM window is write-through (RAM-truth probes: a marker
            // written then INVALIDATE-read comes back intact, i.e. it was
            // already in RAM).  A band writeback was tried and is
            // REMOVED: the ROM cc writeback wedges the cache/AXI fabric
            // shared with the S-side walker (see the note at the handoff
            // wback), which made the first kernel fetch fault every boot.
            // ESP32-S31: phase_1's copy_args relocated cfg.args into the
            // krn_struct RAM image that phase_2 stages for the kernel -
            // rewrite the XArg/MREx records there so the kernel parses the
            // same model the loader uses (PSRAM main / HP extra).
            #[cfg(feature = "esp32s31")]
            unsafe {
                println!(
                    "EDIT2 args base={:x} firstword={:08x}",
                    cfg.args.base as usize,
                    *(cfg.args.base)
                );
                for tag in cfg.args.iter() {
                    if tag.name == u32::from_le_bytes(*b"XArg") {
                        let d = tag.data.as_ptr() as *mut u32;
                        d.add(2).write(0x5000_0000); // sram_start = PSRAM
                        d.add(3).write(0x0100_0000); // sram_size = 16 MiB (12.50: full write delivery proven)
                    } else if tag.name == u32::from_le_bytes(*b"MREx") {
                        let d = tag.data.as_ptr() as *mut u32;
                        // entry 1: PSRAM extra -> HP-SRAM extra
                        if tag.size as usize / mem::size_of::<u32>() >= 8 {
                            d.add(4).write(0x2f00_0000);
                            d.add(5).write(0x0006_0000);
                        }
                    }
                }
            }
            phase_2(&mut cfg, env_variables, None);
        }

        #[cfg(any(feature = "debug-print", feature = "swap"))]
        if VDBG || SDBG {
            check_load(&mut cfg);
        }
        println!("done initializing for cold boot.");
        #[cfg(feature = "bao1x")]
        {
            // cleanup the leaked key to the backup registers
            let mut buram = bao1x_hal::buram::BackupManager::new();
            bao1x_api::bollard!(bao1x_hal::sigcheck::die_no_std, 4);
            // safety: this specific region is not part of the hash-checked register bank
            unsafe {
                buram.store_slice_no_hash(&[0u8; 32], bao1x_hal::buram::ERASURE_PROOF_RANGE_BYTES.start);
            }
            bao1x_api::bollard!(bao1x_hal::sigcheck::die_no_std, 4);
        }
    }
    #[cfg(feature = "resume")]
    if clean {
        // resume path
        use utralib::generated::*;
        // flip my self-power-on switch: otherwise, I might turn off before the whole sequence is finished.
        let mut power_csr = CSR::new(utra::power::HW_POWER_BASE as *mut u32);
        power_csr.rmwf(utra::power::POWER_STATE, 1);
        power_csr.rmwf(utra::power::POWER_SELF, 1);

        // TRNG virtual memory mapping already set up, but we pump values out just to make sure
        // the pipeline is fresh. Simulations show this isn't necessary, but I feel paranoid;
        // I worry a subtle bug in the reset logic could leave deterministic values in the pipeline.
        let trng_csr = CSR::new(utra::trng_kernel::HW_TRNG_KERNEL_BASE as *mut u32);
        for _ in 0..4 {
            while trng_csr.rf(utra::trng_kernel::URANDOM_VALID_URANDOM_VALID) == 0 {}
            trng_csr.rf(utra::trng_kernel::URANDOM_URANDOM);
        }
        // turn on the kernel UART.
        let mut uart_csr = CSR::new(utra::uart::HW_UART_BASE as *mut u32);
        uart_csr.rmwf(utra::uart::EV_ENABLE_RX, 1);

        // setup the `susres` register for a resume
        let mut resume_csr = CSR::new(utra::susres::HW_SUSRES_BASE as *mut u32);
        // set the resume marker for the SUSRES server, noting the forced suspend status
        if was_forced_suspend {
            resume_csr.wo(
                utra::susres::STATE,
                resume_csr.ms(utra::susres::STATE_RESUME, 1)
                    | resume_csr.ms(utra::susres::STATE_WAS_FORCED, 1),
            );
        } else {
            resume_csr.wfo(utra::susres::STATE_RESUME, 1);
        }
        resume_csr.wfo(utra::susres::CONTROL_PAUSE, 1); // ensure that the ticktimer is paused before resuming
        resume_csr.wfo(utra::susres::EV_ENABLE_SOFT_INT, 1); // ensure that the soft interrupt is enabled for the kernel to kick
        println!("clean suspend marker found, doing a resume!");

        // trigger the interrupt; it's not immediately handled, but rather checked later on by the kernel on
        // clean resume
        resume_csr.wfo(utra::susres::INTERRUPT_INTERRUPT, 1);
    }

    // condense debug and resume arguments into a single register, so we have space for XPT
    let debug_resume = if cfg.debug { 0x1 } else { 0x0 } | if clean { 0x2 } else { 0x0 };
    if !clean {
        #[cfg(feature = "bao1x")]
        {
            // clean it twice, just in case the first cleanup was glitched past
            let mut buram = bao1x_hal::buram::BackupManager::new();
            bao1x_api::bollard!(bao1x_hal::sigcheck::die_no_std, 4);
            // safety: this specific region is not part of the hash-checked register bank
            unsafe {
                buram.store_slice_no_hash(&[0u8; 32], bao1x_hal::buram::ERASURE_PROOF_RANGE_BYTES.start);
            }
            bao1x_api::bollard!(bao1x_hal::sigcheck::die_no_std, 4);
        }

        // The MMU should be set up now, and memory pages assigned to their
        // respective processes.
        let krn_struct_start = cfg.sram_start as usize + cfg.sram_size - cfg.init_size + cfg.swap_offset;
        #[cfg(feature = "swap")]
        if SDBG && VDBG {
            const CHUNK_SIZE: usize = 2;
            // activate to debug stack smashes. RPT should be 0's here (or at least valid PIDs) if stack did
            // not overflow.
            for (_i, _r) in cfg.runtime_page_tracker[cfg.runtime_page_tracker.len() - 512..]
                .chunks(CHUNK_SIZE)
                .enumerate()
            {
                println!("  rpt {:08x}: {:02x?}", cfg.runtime_page_tracker.len() - 512 + _i * CHUNK_SIZE, _r);
            }
        }
        // Add a static check for stack overflow, using a heuristic that the last 64 entries of the RPT
        // ought to be a valid PID. A stack smash is likely to write something that does not obey
        // this heuristic within that range (any stack-stored pointer, for example, will break this).
        for &check in cfg.runtime_page_tracker[cfg.runtime_page_tracker.len() - 64..].iter() {
            assert!(
                // use .to_le() to access the structure because SwapAlloc can either be a u8 or a composite
                // type, and .to_le() can do the right thing for both cases.
                check.to_le() <= cfg.processes.len() as u8,
                "RPT looks corrupted, suspect stack overflow in loader. Increase GUARD_MEMORY_BYTES!"
            );
        }
        // compute the virtual addresses of all of these "manually"
        let arg_offset = cfg.args.base as usize - krn_struct_start + KERNEL_ARGUMENT_VA;
        let ip_offset = cfg.processes.as_ptr() as usize - krn_struct_start + KERNEL_ARGUMENT_VA;
        let rpt_offset =
            cfg.runtime_page_tracker.as_ptr() as usize - krn_struct_start + KERNEL_ARGUMENT_VA;
        let xpt_offset = cfg.extra_page_tracker.as_ptr() as usize - krn_struct_start + KERNEL_ARGUMENT_VA;

        // this can help debug XPT allocation issues
        #[cfg(feature = "verbose-debug")]
        {
            println!(
                "RPT len: {:x} / XPT len: {:x}",
                cfg.runtime_page_tracker.len(),
                cfg.extra_page_tracker.len()
            );
            fn xpt_index_to_addr(cfg: &BootConfig, idx: usize) -> Option<usize> {
                let mut offset = 0;
                for region in cfg.regions.iter() {
                    let pages_in_region = (region.length as usize + PAGE_SIZE - 1) / PAGE_SIZE;
                    if idx < offset + pages_in_region {
                        let within = idx - offset;
                        return Some(region.start as usize + within * PAGE_SIZE);
                    }
                    offset += pages_in_region;
                }
                None
            }
            for (i, chunk) in cfg.extra_page_tracker.chunks(16).enumerate() {
                if !chunk.iter().all(|&x| x == 0) {
                    println!("{:08x} ({:x?}): {:x?}", i * 16, xpt_index_to_addr(&cfg, i * 16), chunk);
                }
            }
        }

        #[cfg(not(feature = "atsama5d27"))]
        let _tt_addr = { cfg.processes[0].satp };
        #[cfg(feature = "atsama5d27")]
        let _tt_addr = { cfg.processes[0].ttbr0 };
        println!(
            "Jumping to kernel @ {:08x} with map @ {:08x} and stack @ {:08x} (kargs: {:08x}, ip: {:08x}, rpt: {:08x}, xpt: {:08x})",
            cfg.processes[0].entrypoint,
            _tt_addr,
            cfg.processes[0].sp,
            arg_offset,
            ip_offset,
            rpt_offset,
            xpt_offset,
        );

        // save a copy of the computed kernel registers at the bottom of the page reserved
        // for the bootloader stack. Note there is no stack-smash protection for these arguments,
        // so we're definitely vulnerable to e.g. buffer overrun attacks in the early bootloader.
        //
        // Probably the right long-term solution to this is to turn all the bootloader "loading"
        // actions into "verify" actions during a clean resume (right now we just don't run them),
        // so that attempts to mess with the args during a resume can't lead to overwriting
        // critical parameters like these kernel arguments.
        #[cfg(not(feature = "atsama5d27"))]
        unsafe {
            let backup_args: *mut [u32; 8] = BACKUP_ARGS_ADDR as *mut [u32; 8];
            (*backup_args)[0] = arg_offset as u32;
            (*backup_args)[1] = ip_offset as u32;
            (*backup_args)[2] = rpt_offset as u32;
            (*backup_args)[3] = cfg.processes[0].satp as u32;
            (*backup_args)[4] = cfg.processes[0].entrypoint as u32;
            (*backup_args)[5] = cfg.processes[0].sp as u32;
            (*backup_args)[6] = if cfg.debug { 1 } else { 0 };
            (*backup_args)[7] = xpt_offset as u32;
            #[cfg(feature = "debug-print")]
            {
                if VDBG {
                    println!("Backup kernel args:");
                    for &arg in (*backup_args).iter() {
                        println!("0x{:08x}", arg);
                    }
                }
            }
        }

        // ESP32-S31: route peripheral IRQs to Xous CLIC ids and install the
        // resident machine-mode trampoline that forwards CLIC interrupts to
        // the S-mode kernel (see loader/src/platform/esp32s31.rs).
        #[cfg(feature = "esp32s31")]
        {
            // Vendor-style handoff (mirrors OpenSBI->Linux): mret with
            // satp=BARE to an identity-executed stub in HP-SRAM; the stub
            // writes the Sv32 root, fences, and jumps to the kernel's high
            // VA.  All tables live in HP-SRAM, INSIDE the trampoline asm's
            // proven writeback range (0x2f000000-0x2f080000) - the JTAG
            // confirmed HP-SRAM stores deliver to the physical view, while
            // the PSRAM-window write path does not (the part keeps the init
            // poison; the dirty lines never reach it).
            unsafe {
                let rd = |a: usize| (a as *const u32).read_volatile();
                let wr = |a: usize, v: u32| (a as *mut u32).write_volatile(v);
                // Root B's identity L0 fills (HP pages 0x2f014000-0x2f01b000:
                // APB/HP/PSRAM identity tables + the MAEE-alt aliases) were
                // deleted 2026-10-27.  Their only consumer was root B itself;
                // bootconfig/phase2 map_page_32 builds the real maps with its
                // own L0 children, and the live JTAG audit of the process
                // routes confirmed no identity entries are consumed there.
                // The boot root is the pid1 route built by bootconfig/
                // phase2 (processes[0].satp -> 0x50369000).  It carries
                // the kargs/PSRAM identity (slot 320), the debug-UART
                // alias (via 1023 child) and minielf's window child
                // (1021).  From the old hand-built "root B" (HP page
                // 0x2f01e000, retired 2026-10-27) it inherits the KVA
                // child (1022, below) and the shared kernel-struct child
                // (1023, via the repoint loop below).  All identity
                // L0s, the MAEE-alt aliases, the peripheral identity
                // (HP and APB) and the 0x2040_0000 superpage are gone:
                // the kernel reaches MMIO only through the krn_l0
                // 0xffe0_xxxx aliases (present in every root).
                let krn_page = (cfg.processes[0].satp & 0x3f_ffff) << 12;
                // The kernel's fixed KVAs - PAGE_TABLE_ROOT_OFFSET
                // (0xff800000) and CONTEXT_OFFSET - must resolve in the ACTIVE root.
                // They are planted into the pid1 boot root (and via krn_l0, into every process
                // root).  Shape mirrors MemoryMapping::allocate():
                // L1[1022] -> L0, L0[0] = this root, context pages at
                // CONTEXT_OFFSET, L0[2] = XPRIV mailbox. HP-SRAM is
                // outside sram_start (PSRAM), so these pages are never
                // handed out by the kernel allocator - the change_owner
                // marks below are belt-and-braces.
                let kva_l0 = 0x2f04_0000usize; // KVA L0 (self/ctx/XPRIV)
                let ctx_pg = 0x2f04_1000usize; // thread-context page 0
                #[cfg(feature = "fpu_enabled")]
                let ctx_pg2 = 0x500f_f000usize; // thread-context page 1 (FPU state)
                let ctx_index = (crate::consts::CONTEXT_OFFSET >> 12) & 0x3ff;
                let krn_l0 = 0x2f04_4000usize; // kernel-struct L0 (root[1023] child)
                unsafe {
                    let k = kva_l0 as *mut u32;
                    for i in 0..1024 { k.add(i).write_volatile(0); }
                    // L0[0]: VA 0xff800000 -> the pid1 boot root itself, so
                    // map_page_inner can edit the live L1 under it.
                    k.add(0)
                        .write_volatile(((krn_page >> 12) << 10) as u32 | 0xC7);
                    // Context pages at CONTEXT_OFFSET (one page, two with FPU).
                    k.add(ctx_index)
                        .write_volatile(((ctx_pg >> 12) << 10) as u32 | 0xC7);
                    #[cfg(feature = "fpu_enabled")]
                    k.add(ctx_index + 1)
                        .write_volatile(((ctx_pg2 >> 12) << 10) as u32 | 0xC7);
                    // L0[2]: VA 0xff802000 -> XPRIV mailbox @ 0x2f06a000
                    // (platform::esp32s31::XPRIV_VMEM).  HP-SRAM is not in
                    // RAM/extra regions, so the kernel's map_range of it
                    // would fail claim() - the platform code now relies on
                    // this loader mapping instead.
                    k.add(2)
                        .write_volatile(((0x2f060_000usize >> 12) << 10) as u32 | 0xC7);
                    let c = ctx_pg as *mut u32;
                    for i in 0..1024 { c.add(i).write_volatile(0); }
                    #[cfg(feature = "fpu_enabled")]
                    {
                        let c2 = ctx_pg2 as *mut u32;
                        for i in 0..1024 { c2.add(i).write_volatile(0); }
                    }


                    // root[1023]: was a bogus LEAF superpage (0x0bc07cd7 ->
                    // PA 0x2f11f000, past end of HP-SRAM).  Make it the
                    // kernel-struct L0 so map_page can insert entries there.
                    let kl = krn_l0 as *mut u32;
                    for i in 0..1024 { kl.add(i).write_volatile(0); }
                    // Trap-entry default stack: asm.S does `li sp, 0xfffefff0`
                    // before jumping to _start_trap_rust, so VA 0xfffec000-
                    // VA 0xfffec000-0xfffef000 must be backed (16 KB grows down from
                    // 0xfffefff0).  Back it in PSRAM: HP-SRAM above ~0x2f041fff
                    // returns bus errors on S-mode access (scause 0x10000007 at
                    // 0x2f046000-0x2f049000, while 0x2f041000 works), PSRAM is
                    // the kernel's proven R/W region, and the pages are reserved
                    // via change_owner below.  0x50354000-0x50357fff avoids the
                    // kernel stack page at 0x50350000 (phase2 esp32s31 special)
                    // and the dead PTE-probe scratch at 0x50360000+.
                    kl.add(0x3ec).write_volatile(0x140D_50C7); // 0xfffec000 -> 0x50354000
                    kl.add(0x3ed).write_volatile(0x140D_54C7); // 0xfffed000 -> 0x50355000
                    kl.add(0x3ee).write_volatile(0x140D_58C7); // 0xfffee000 -> 0x50356000
                    kl.add(0x3ef).write_volatile(0x140D_5CC7); // 0xfffef000 -> 0x50357000
                    // Relocated kernel (last superpage): map the high-VA
                    // kernel image into root[1023] so the active handoff root
                    // can execute it.  Kernel is linked at 0xffd00000/0xffd80000.
                    // TEXT+RODATA physically reside in HP-SRAM at 0x2f020000
                    // (kernel instruction fetch off the PSRAM pixel-DMA path:
                    // the LCD AFIFO phase drift under typing load is
                    // PSRAM-bandwidth contention - see esp32-s31-boot.md
                    // 12.41); map VA -> PA explicitly (no more slot-320
                    // identity).
                    //
                    // TEXT budget: 24 pages, 0x2f020000..0x2f038000 (all
                    // below the S-mode bus-fault boundary at ~0x2f042000;
                    // covers text+rodata+the .data LMA spill at VA
                    // 0xffd14000 -> PA 0x2f02c000).  phase1 asserts the
                    // image fits.
                    //
                    // DATA+BSS stay in PSRAM at 0x50328000 (64 pages): the
                    // link.x RAM region is 512K and the kernel's runtime
                    // heap/structures live past .bss - cutting this mapping
                    // to the image size alone faults those stores (cause
                    // 0xE dumps) and corrupts kernel state.  Data traffic
                    // is small vs instruction fetch, so the contention win
                    // is nearly all in the text move.
                    for i in 0..24usize {
                        // text: VA 0xffd00000+i*4K -> PA 0x2f020000+i*4K (S-only RWX)
                        kl.add(0x100 + i).write_volatile((0x0BC0_8000usize + i * 0x400) as u32 | 0xCF);
                    }
                    for i in 0..64usize {
                        // data: VA 0xffd80000+i*4K -> PA 0x50328000+i*4K (S-only RW)
                        kl.add(0x180 + i).write_volatile((0x140C_A000usize + i * 0x400) as u32 | 0xC7);
                    }
                    // Early MMIO aliases in the kernel superpage (S-only RW).
                    // Kernel platform init registers CACHE_L1, SYSTIMER, and
                    // UART0 through MemoryManager; these aliases also make
                    // pre-init diagnostics and cache maintenance available.
                    kl.add(0x200).write_volatile(0x080E_28C7); // UART0
                    kl.add(0x202).write_volatile(0x0B00_00C7); // CACHE_L1
                    kl.add(0x204).write_volatile(0x080E_64C7); // SYSTIMER
                    // init region (args+processes+RPT+XPT, all kernel-owned):
                    // VA 0xffc00000+i*4K -> PA init_pa+i*4K, S-only RW, superpage.
                    // The RPT is a normal runtime-sized kernel array; the kernel
                    // reaches it TRANSLATED (satp != 0) at KERNEL_ARGUMENT_VA +
                    // (rpt - krn_struct_start).  The M-mode loader stages/marks it
                    // at the PA (bare).  Size is dynamic (init_size), NOT hardcoded.
                    let init_pa =
                        cfg.sram_start as usize + cfg.sram_size - cfg.init_size + cfg.swap_offset;
                    let init_pages = cfg.init_size.div_ceil(4096);
                    assert!(init_pages <= 0x100, "init region overlaps kernel text in superpage");
                    for i in 0..init_pages {
                        let pa = init_pa + i * 4096;
                        kl.add(i).write_volatile(((pa >> 12) << 10) as u32 | 0xC7);
                    }
                    // phase2's "copy MMU page 1023 into every process" ran
                    // before krn_l0 existed and gave processes the OLD
                    // L0 @0x2f016000 (no trap-stack entries).  The kernel's
                    // _start_trap runs `li sp, 0xfffefff0` under the
                    // FAULTING process's root, so every root must map the
                    // trap stack: repoint all of them (processes[0] = the
                    // pid1 boot root included) at the shared krn_l0.
                    for proc in cfg.processes.iter() {
                        let root_pa = (proc.satp as usize) << 12;
                        if proc.satp != 0 {
                            unsafe {
                                ((root_pa + 1023 * 4) as *mut u32)
                                    .write_volatile(((krn_l0 >> 12) << 10) as u32 | 1);
                            }
                        }
                    }
                    // Reserve the four trap-stack pages: PSRAM is an extra
                    // region, so change_owner() marks the XPT (RPT only
                    // covers the 96 HP-SRAM pages).
                    for pa in [0x5035_4000usize, 0x5035_5000, 0x5035_6000, 0x5035_7000, 0x500f_f000] {
                        cfg.change_owner(1, pa);
                    }
                    // Mark the hand-picked/hand-written HP pages as used.
                    // HP-SRAM is an EXTRA region now (PSRAM = main), so
                    // change_owner() books them in the HP section of the
                    // XPT: anything unmarked would get handed to processes
                    // by the demand pager - wiping the context page, the
                    // window/KVA/CLIC L0s, and the trap handlers.
                    // (change_owner dispatches RAM-vs-region by address;
                    // re-marking an already-owned page is a no-op.)
                    for pa in [
                        0x2f01c_000usize, // root A + jvt/M-redirect/S-diag
                        0x2f01d_000,      // stub + M DIAG handler @0x2f01d100
                        0x2f01e_000,      // root B
                        0x2f040_000,      // KVA L0 (root/context/XPRIV aliases)
                        0x2f041_000,      // thread-context page (PROCESS static!)
                        0x2f043_000,      // PAGE_TABLE_OFFSET window L0
                        0x2f044_000,      // krn_l0 (trap stack + root[1023])
                        0x2f045_000,      // CLIC identity L0
                        // (0x2f06b_000, the USB keyboard DWC2 buffer-DMA
                        //  scratch, is deliberately NOT marked: it sits
                        //  outside every region - never claimable, which is
                        //  the point - and change_owner panics for
                        //  non-region addresses.  The kernel's esp32s31
                        //  claim-bypass lets the keyboard service MapMemory
                        //  it directly.  See esp32-s31-boot.md 12.40.)
                    ] {
                        cfg.change_owner(1, pa);
                    }
                    // Kernel image pages now live in HP-SRAM (text/rodata at
                    // 0x2f020000, data/bss at 0x2f038000): mark the whole
                    // 0x2f020000-0x2f040000 window kernel-owned so the
                    // demand pager never hands these RPT-covered HP pages out.
                    for pa in (0x2f020_000usize..0x2f040_000).step_by(4096) {
                        cfg.change_owner(1, pa);
                    }
                    // S-diag handler + stash pages (PSRAM) - RPT-reserve so
                    // the demand pager never hands them out.
                    cfg.change_owner(1, 0x5035_8000);
                    cfg.change_owner(1, 0x5035_9000);
                    // LCD framebuffer reservation: 0x50000000-0x500C0000
                    // (768 KiB FB + descriptor ring) at the base of the
                    // PSRAM window.  This range is ROM-MSPI-backed (unlike
                    // the void above the 4 MiB pool: reads return 0addbad0,
                    // writes drop silently) and sits below every loader
                    // allocation (kernel image 0x50308000+, IniF descending
                    // from 0x503f7000), so marking it owner-1 costs nothing
                    // but keeps the demand pager's hands off it.  The
                    // graphics server maps it via the PSRAM identity L0
                    // (slot 320) and the AXI DMA reads it directly; PMA[3]
                    // (loader/platform) makes it uncached so CPU stores
                    // land in RAM for the DMA.
                    for i in 0..192 {
                        cfg.change_owner(1, 0x5000_0000usize + i * 0x1000);
                    }
                    println!(
                        "FB RPT marks [0..8]: {:02x?}",
                        &cfg.runtime_page_tracker[0..8]
                    );
                    // The kernel reads the STAGED copy of the RPT: phase2
                    // copies the krn_struct block (args/processes/RPT/XPT)
                    // to KERNEL_ARGUMENT_OFFSET BEFORE this block runs, so
                    // the source-table marks above never reach it (observed:
                    // marks [01;8] printed here, yet the demand pager handed
                    // the FB pages out at runtime).  Mark the staged table
                    // as well.  WORD-granular stores only: the PSRAM window
                    // drops byte-granular stores (phase2.rs stage copy).
                    #[cfg(feature = "esp32s31")]
                    unsafe {
                        let staged = (KERNEL_ARGUMENT_OFFSET
                            + (cfg.runtime_page_tracker.as_ptr() as usize - krn_struct_start))
                            as *mut u32;
                        for w in 0..48 {
                            staged.add(w).write_volatile(0x0101_0101);
                        }
                        println!("FB staged RPT @{:08x} marked (48 words)", staged as usize);
                    }
                    // With PSRAM = MAIN RAM these zones must be reserved in
                    // the RPT (the demand pager hands free RPT pages to
                    // processes): the kernel image + entry stack
                    // (0x50308000..krn-struct), the arg/rpt/xpt staging
                    // (krn_struct_start..sram top, incl. the guard) and the
                    // trap-stack pages.  Everything else at sram top is
                    // reserved by the allocator's init_size accounting and
                    // the product pages by alloc()'s RPT marks.
                    {
                        let sram = cfg.sram_start as usize;
                        let top = sram + cfg.sram_size;
                        let krn = sram + cfg.sram_size - cfg.init_size;
                        let mut mark = |a: usize| {
                            let idx = (a - sram) / 4096;
                            if idx < cfg.runtime_page_tracker.len() {
                                cfg.runtime_page_tracker[idx] = crate::XousAlloc::from(1);
                            }
                        };
                        // image + staging + trap stack
                        for a in (0x5030_8000usize..0x5035_8000).step_by(4096) {
                            mark(a);
                        }
                        // krn_struct zone up to sram top
                        for a in (krn..top).step_by(4096) {
                            mark(a);
                        }
                        // The staged process images, page tables and L0s
                        // (0x50358000..krn): the kernel's demand pager must
                        // never hand these out - they are live data the
                        // process mappings point into. Unmarked, the first
                        // service to map extra MMIO pages (e.g. the USB
                        // host driver) got a page here and corrupted the
                        // last process's stack L0 ("couldn't reserve stack:
                        // ShareViolation" in PID16 setup, deterministic).
                        for a in (0x5035_8000usize..krn).step_by(4096) {
                            mark(a);
                        }
                        println!(
                            "RPT reserved: image 0x50308000..0x50358000, staging 0x50358000..{:08x}, krn zone {:08x}..{:08x}",
                            krn, krn, top
                        );
                        // The kernel reads the STAGED copy of the RPT at
                        // KERNEL_ARGUMENT_OFFSET (phase2 copied it before
                        // this block runs), so the source-table marks above
                        // never reach it: the demand pager hands the
                        // staging pages - process roots, L0 tables, stack
                        // L0s - out to processes, which zeropage/overwrite
                        // live page tables ("page wasn't shared" panics,
                        // wild jumps, dead schedulers).  Mark the staged
                        // table like the FB+font block above.  WORD stores
                        // only (byte stores drop through the PSRAM window).
                        // Pages 0x50308000/4K=776 .. 0x50400000/4K=1024.
                        #[cfg(feature = "esp32s31")]
                        unsafe {
                            let staged = (KERNEL_ARGUMENT_OFFSET
                                + (cfg.runtime_page_tracker.as_ptr() as usize - krn_struct_start))
                                as *mut u32;
                            for w in (776 / 4)..(1024 / 4) {
                                staged.add(w).write_volatile(0x0101_0101);
                            }
                            println!("staging staged RPT @{:08x} marked (62 words)", staged as usize);
                        }
                    }

                    // L1[1022] -> kva_l0 for the pid1 route (the boot root):
                    // PAGE_TABLE_ROOT_OFFSET self-map, thread-context page
                    // and XPRIV mailbox must resolve from the first kernel
                    // instruction.  L1[1023] -> krn_l0 is planted by the
                    // loop below (it covers processes[0] too).  The CLIC
                    // identity L0 (old root-B slot 66) was vestigial and
                    // deleted; the CLIC is machine-only via the XPRIV path.
                    ((krn_page as *mut u32).add(1022))
                        .write_volatile(((kva_l0 >> 12) << 10) as u32 | 1);

                    // Synthesize PAGE_TABLE_OFFSET window entries for every
                    // non-leaf L1 slot of every root.  The loader's
                    // allocator.map_page writes L1+L0 directly and never
                    // creates the window alias
                    // (PAGE_TABLE_OFFSET + vpn1*4096 -> child L0), so the
                    // kernel's reserve_address/virt_to_phys deref faulted
                    // into sepc-redirect garbage: ShareViolation/BadAddress
                    // flakes (reserve @0x20000000, stack @0x7fffd000).
                    // Roots: root B (this one) + every process root
                    // (processes[0] = the phase2-built kernel route).
                    let mut root_list = [0usize; 65];
                    let mut nroots = 0usize;
                    root_list[nroots] = krn_page;
                    nroots += 1;
                    for proc in cfg.processes.iter() {
                        let r = (proc.satp as usize) << 12;
                        if proc.satp != 0 && r != krn_page && nroots < 65 {
                            root_list[nroots] = r;
                            nroots += 1;
                        }
                    }
                    for root_pa in root_list.iter().take(nroots) {
                        let root = (*root_pa) as *mut u32;
                        let win_e = root.add(1021).read_volatile();
                        if win_e & 1 == 0 {
                            println!("window synth: root {:08x} has no pages_l0, skipped", root_pa);
                            continue;
                        }
                        let win = ((win_e >> 10) << 12) as *mut u32;
                        for vpn1 in 0..1024usize {
                            let e = root.add(vpn1).read_volatile();
                            // non-leaf = V set, R/W/X clear
                            if e & 1 == 0 || (e & 0x0E) != 0 {
                                continue;
                            }
                            let child = (e >> 10) << 12; // child L0 PA
                            win.add(vpn1)
                                .write_volatile(((child >> 12) << 10) as u32 | 0xC7);
                        }
                    }
                }
                // Root B retirement (2026-10-27): satp now enters on the
                // pid1 route that bootconfig/phase2 built (the page in
                // processes[0].satp, 0x50369000).  It is made boot-complete
                // above: L1[1022] -> kva_l0 (self-map of the route page,
                // thread-context page, XPRIV mailbox) and L1[1023] -> the
                // shared krn_l0 (kernel init/text/data/trap-stack/MMIO
                // aliases), identical to what every process root carries.
                // "Root A" (0x2f01c000) and the PSRAM `psr` experiment root
                // at 0x50322000 were never loaded into satp; their dead
                // hand-planting was deleted.  The 0x2f01c000 page itself
                // stays live as the M-mode handler at 0x2f01c901.
                // satp enters ASID-free; current_pid() is an in-kernel
                // AtomicU32, so the hardware ASID is decorative.
                let satp_val: u32 = 0x8000_0000 | (krn_page >> 12) as u32;
                // Bare mode: the entry must be the PHYSICAL address of
                // the kernel's entry instruction.  The text was copied to
                // 0x5030b000; the linked entry 0x2f030846 is at offset
                // 0x846 within the text, so the PA = 0x5030b846.
                let entry: u32 = cfg.processes[0].entrypoint as u32; // identity: VA = PA
                let li = |rd_: u32, val: u32| -> [u32; 2] {
                    let hi = ((val as u64 + 0x800) >> 12) as u32 & 0xf_ffff;
                    let lo = (val.wrapping_sub(hi << 12)) & 0xfff;
                    [(hi << 12) | (rd_ << 7) | 0x37,
                     (lo << 20) | (rd_ << 15) | (rd_ << 7) | 0x13]
                };
                // S-mode trampoline stub: set satp to translate the
                // kernel's linked VAs (0x2f03xxxx) to the PSRAM PAs
                // (0x5030xxxx), then jump to the linked entry VA.
                let stub_pa: usize = 0x2f01d_000;
                let mut w: [u32; 14] = [0; 14];
                // csrw satp, x0 (start bare)
                w[0] = 0x1800_1073;
                // li t0, satp_val; csrw satp, t0 (enable translation)
                // ESP32-S31: an S-mode csrw satp that carries ASID bits is
                // silently DROPPED (observed: stub wrote 0x80450322, satp
                // read back 0).  The stub must write MODE|PPN only; the
                // kernel tracks the current PID in an AtomicU32 now, so
                // the hardware ASID isn't consulted at all.
                let p0 = li(5, satp_val);
                w[1] = p0[0]; w[2] = p0[1];
                w[3] = 0x1802_B073; // csrw satp, t0
                // stvec = handler|CLIC-direct
                // stvec is deliberately left untouched here: the kernel writes
                // its own trap vector during boot (kernel/src/arch/riscv/asm.S,
                // `csrw stvec, t0`). Pointing it at a diagnostic dumper sends
                // every kernel S-mode fault into that handler's park loop, which
                // produced total console silence with no panic anywhere.
                w[4] = 0x0000_0013; // nop (was: li t2, diag handler)
                w[5] = 0x0000_0013;
                w[6] = 0x0000_0013; // was: csrw stvec, t2
                // sfence.vma
                w[7] = 0x1200_0073;
                w[8] = 0x1200_0073;
                // li a7, 0 (coldboot - the kernel checks a7 & 2)
                w[9] = 0x0000_0893; // addi a7, zero, 0
                // li t1, ENTRY; jalr x0, 0(t1)
                let p1 = li(6, entry);
                w[10] = p1[0]; w[11] = p1[1];
                w[12] = 0x0003_0067; // jalr x0, 0(t1)
                for i in 0..13 {
                    wr(stub_pa + i * 4, w[i]);
                }
                // The vector slots jump here, so this blob has to be the real
                // handler rather than the older diagnostic dumper copied above:
                // copy `trap_park` (the CLIC handler: mcause decode, LCD ->
                // mideleg+PENDING, foreign -> CLIC clear + mret, unexpected ->
                // disable, records at XPRIV+0xed0..0xf0c) out of its flash XIP
                // home. Every reference in it is an absolute `li` constant, so
                // the copy executes unchanged from HP-SRAM. It is ~620 bytes,
                // 0x2f01c900..0x2f01cb60: above the kernel's own copy of the same
                // code, which lives at the start of this page (0x2f01c000).
                extern "C" {
                    fn trap_park();
                    fn trap_park_end();
                }
                let hstart = trap_park as *const u32 as usize;
                let span = trap_park_end as usize - hstart;
                // Round *up*: `trap_park` is built from rv32imac, so its byte
                // span is not necessarily a multiple of 4. Truncating to
                // span/4 dropped the handler's final encoding; execution then
                // ran off the copy into stale HP-SRAM (the halfword 0x0073 is
                // not a valid compressed instruction), which presented as an
                // M-mode illegal-instruction storm with mepc just past the blob
                // and no records, because the handler never finished a pass.
                let hwords = (span + 3) / 4;
                for i in 0..hwords {
                    wr(
                        0x2f01c_900 + i * 4,
                        core::ptr::read_volatile((hstart + i * 4) as *const u32),
                    );
                }
                // Fall-through guard: a self-loop right after the copy. If the
                // handler ever drops off its own end the hart parks here, so a
                // JTAG PC of 0x2f01c900 + 4*hwords identifies the bug directly
                // instead of executing whatever stale bytes the page holds.
                wr(0x2f01c_900 + hwords * 4, 0x0000_006f); // j .
                wr(0x2f060_000 + 0xf48, hwords as u32); // blob word count, for the dump
                // The NOR proxy likewise has to remain executable when XIP and
                // PSRAM are unavailable. It uses only absolute addresses, so the
                // linked blob can be copied directly to its reserved SRAM home.
                extern "C" {
                    fn s31_flash_service();
                    fn s31_flash_service_end();
                }
                let fstart = s31_flash_service as *const u32 as usize;
                let fspan = s31_flash_service_end as usize - fstart;
                let fwords = (fspan + 3) / 4;
                for i in 0..fwords {
                    wr(
                        0x2f067_000 + i * 4,
                        core::ptr::read_volatile((fstart + i * 4) as *const u32),
                    );
                }
                wr(0x2f067_000 + fwords * 4, 0x0000_006f); // j .
                // The core masks mtvec's base to 4 KiB and always fetches its
                // vector slot at (mtvec & ~0xfff) + 4*id. stage-1 states the rule
                // outright: "mtvec/stvec are WARL-forced to CLIC mode (MODE=3,
                // base 4 KiB aligned) and synchronous exceptions execute vector
                // slot 0, so every slot must be a 4-byte jump, never a data
                // table". Every mtvec value used here until now (0x2f01c901,
                // 0x2f01d101) therefore landed the table at 0x2f01c000 or
                // 0x2f01d000 - the first is the root page tables, so the vector
                // fetch executed PTE data, jumped into garbage, and came back as
                // mcause 0x30000001 (M-mode instruction access fault) with mepc
                // running away through 0x1021eaxx: that is the 'T'+hex firehose
                // in the boot log, and the reason no handler ever appeared to
                // run. Traps *were* being taken.
                //
                // Slot 0 serves synchronous exceptions; slots 16+ serve routed
                // peripheral ids (0-15 are reserved). All jump to the handler blob
                // staged above at 0x2f01c900. The slots live in the 4 KiB-aligned
                // page 0x2f01d000, occupying +0x000..+0x0bf, which is free: the
                // S-diag stash in that page only starts at +0x700, and the DIAG
                // handler staged later in this page sits at +0x100.
                fn jal(from: usize, to: usize) -> u32 {
                    // JAL x0, offset: opcode 0x6f, rd = x0. RV32I immediate
                    // layout: inst[31] = imm[20], inst[30:21] = imm[1:10],
                    // inst[20] = imm[11], inst[19:12] = imm[12:19]. Checked
                    // against the assembler, which emitted 0x0800006f for `j`
                    // from 0x40020180 to 0x40020200 (offset +0x80).
                    let i = to.wrapping_sub(from) as u32;
                    0x6f | (((i >> 20) & 1) << 31)
                        | (((i >> 1) & 0x3ff) << 21)
                        | (((i >> 11) & 1) << 20)
                        | (((i >> 12) & 0xff) << 12)
                }
                let vbase = 0x2f01d_000usize;
                // mtvec slot 0 handles synchronous exceptions. mtvt=d040 is a
                // separate table of handler ADDRESSES (not jump instructions),
                // indexed by peripheral id, matching ESP-IDF's working table.
                for i in 0..16usize {
                    wr(vbase + i * 4, jal(vbase + i * 4, 0x2f01c_900));
                }
                for i in 0..48usize {
                    wr(vbase + 0x40 + i * 4, 0x2f01c_900u32);
                }
                core::arch::asm!(
                    "li   t0, 0x2f01d000",
                    "ori  t0, t0, 3",              // CLIC mode, 4 KiB-aligned base
                    "csrw mtvec, t0",
                    "li   t1, 0x2f01d040",
                    "csrw 0x307, t1",               // mtvt: CLIC interrupt table, as in ESP-IDF
                    "csrw 0x347, 0x1f",            // MINTTHRESH: reference value
                    out("t0") _,
                    out("t1") _,
                    options(nomem, nostack),
                );
                // Delivery: call the ROM's own Cache_WriteBack_Addr for
                // every HP-SRAM region the walker or the kernel fetch will
                // read from RAM (the hand-rolled cc register sequence has
                // never verified delivery).  Then invalidate the I-cache
                // so the fetch side refills from the now-correct RAM.
                unsafe {
                    let wback: unsafe extern "C" fn(u32, u32, u32) -> i32 =
                        core::mem::transmute(0x2F80_05F0usize);
                    let inv: unsafe extern "C" fn(u32, u32, u32) -> i32 =
                        core::mem::transmute(0x2F80_05E8usize);
                    let map_d = 0x10u32; // CACHE_MAP_L1_DCACHE
                    let map_i = 0x3u32; // CACHE_MAP_L1_ICACHE_0|1
                    // tables + stub + handler: 0x2f019000-0x2f01f000
                    // Use the manual cache-controller writeback (the ROM's
                    // Cache_WriteBack_Addr returns rc=1 for the HP-SRAM and
                    // does NOT deliver the writes to RAM).
                    //
                    // The manual cache-controller writeback is DISABLED:
                    // everything in HP-SRAM is now written under the
                    // construction-uncached PMA14=0xc (RAM-direct), so
                    // there are no dirty lines to flush - and the cc op's
                    // flapping busy bit ('w'/'x') makes it both
                    // undependable and the prime suspect for wedging the
                    // cache/AXI fabric shared with the S-side walker.
                    // Keep only the I-cache invalidate for the
                    // stub/handler region (speculative fills).
                    inv(map_i, 0x2f019_000, 0x6_000);
                    inv(map_i, 0x2f067_000, 0x1_000);
                    // kernel copy: 0x2f020000-0x2f03c000 (text+rodata+data in HP-SRAM)
                    wback(map_d, 0x2f020_000, 0x1c_000);
                    inv(map_i, 0x2f020_000, 0x1c_000);
                    // The kernel itself now executes from HP-SRAM (see the
                    // krn_l0 mapping above); this range still needs the
                    // writeback because the arg/RPT/XPT staging, the process
                    // roots + L0 tables (0x5035e000-0x503d9000) and the
                    // RPT/krn zone (0x503fb000..0x50400000) live in cached
                    // PSRAM, and the non-coherent walker reads RAM.
                    // 0x44000 covers the arg staging at 0x50340000.
                    // 0xF8000 covers the arg staging, the process roots +
                    // L0 tables (0x5035e000-0x503d9000) AND the RPT/krn
                    // zone (0x503fb000..0x50400000): all are written
                    // through the cached PSRAM window, and the
                    // non-coherent walker reads RAM. Without the wback the
                    // walker saw stale RPT entries (the staging pages were
                    // handed out as free) and stale stack-L0 entries,
                    // which surfaced as the flaky/then-deterministic
                    // "couldn't reserve stack: ShareViolation" in PID16
                    // setup.
                    // 12.50: with the 16 MiB pool the init staging moves to
                    // the new pool top (init_pa = 0x51000000 - init_size),
                    // so the writeback must span the whole pool above the
                    // image: [0x50308000, 0x51000000) = 0xCF8000 bytes.
                    let prc = wback(map_d, 0x5030_8000, 0xcf8_000);
                    println!("psram wback rc={}", prc);
                    inv(map_i, 0x5030_8000, 0xcf8_000);
                }
                // M-mode mtvec = the redirect handler, set LATE so
                // nothing in the boot flow overwrites it.  The S31
                // hardwires S-origin access faults to M-mode; this handler
                // skips the faulting access (mepc += 4, mret) so the
                // kernel runs through them.
                // Handoff: enable translation in M-mode and mret straight to
                // the kernel's VA.  S-mode `csrw satp` is unreliable on this
                // chip (it wedges / is dropped), so a stub that enables
                // translation in S-mode leaves satp=BARE and the kernel then
                // reads its argument VAs as physical addresses (kernel text).
                // M-mode is untranslated regardless of satp, so programming
                // satp here is safe and the mret enters S-mode with the
                // phase2 kernel tables already active.
                cfg.processes[0].satp = (satp_val as usize) | (1 << 22); // ASID = pid 1 (kernel)
                cfg.processes[0].entrypoint = entry as usize;
                // phase2 staged the kernel's InitialProcess[] into PSRAM
                // (and the backup args above) BEFORE this root-B
                // assignment, so the kernel's PID1 mapping would
                // activate() into root A - which lacks the KVA window,
                // trap-stack, CLIC and XPRIV entries (thread reads under
                // root A return PSRAM 0x55 fill -> the kernel resumed at
                // 0x55555555).  satp is InitialProcess's first field;
                // rewrite both staged copies so PID1 == the boot root.
                unsafe {
                    let staged_ip = (cfg.processes.as_ptr() as usize
                        - krn_struct_start
                        + KERNEL_ARGUMENT_OFFSET)
                        as *mut usize;
                    staged_ip.write(cfg.processes[0].satp as usize);
                    ((BACKUP_ARGS_ADDR + 3 * core::mem::size_of::<u32>()) as *mut u32)
                        .write_volatile(cfg.processes[0].satp as u32);
                }
                println!(
                    "tramp: satp={:08x} entry={:08x} stub={:08x} L1[1022]={:08x}",
                    satp_val, entry, stub_pa, rd(krn_page + 1022 * 4)
                );
            }
        #[cfg(feature = "esp32s31")]
        println!(
            "handoff: satp={:08x} entry={:08x} sp={:08x} flags={:x}",
            cfg.processes[0].satp,
            cfg.processes[0].entrypoint,
            cfg.processes[0].sp,
            debug_resume
        );
        #[cfg(feature = "esp32s31")]
        {
            // ESP32-S31: route peripheral IRQs to Xous CLIC ids and install
            // the resident machine-mode trampoline that forwards CLIC
            // interrupts to the S-mode kernel (see loader/src/platform/esp32s31.rs).
            crate::platform::route_interrupts();
            crate::platform::install_trampoline();
            // Cache delivery: writeback the kernel copy and the tables,
            // then Cache_Invalidate_All for BOTH I and D caches - this
            // forces everything to re-fetch from RAM on the next access.
            unsafe {
                let wback: unsafe extern "C" fn(u32, u32, u32) -> i32 =
                    core::mem::transmute(0x2F80_05F0usize);
                let inv_all: unsafe extern "C" fn(u32) =
                    core::mem::transmute(0x2F80_05F8usize);
                wback(0x10, 0x5030_8000, 0x44_000); // covers arg staging at 0x50340000
                // ESP32-S31: deliver EVERY PSRAM structure the walker or the
                // S-side will read: the allocator band (struct zone + all
                // product pages: process roots, KVA/window/CLIC L0s, stack
                // pages - all created during phase2/main.rs AFTER any
                // earlier flush point) and the relocated S-diag page.
                // Loader PSRAM stores are write-back cached; without this
                // the walker reads stale RAM (and the S-diag page read back
                // as 0xafabaaaa).  This is the LAST write point before mret.
                {
                    let sram_end = (cfg.sram_start as usize) + cfg.sram_size;
                    let lo = cfg.get_top() as usize;
                    if sram_end > lo {
                        wback(0x10, lo as u32, (sram_end - lo) as u32);
                    }
                }
                // ESP32-S31: deliver the PSRAM page-table band (all
                // roots/L0s/stacks from the PSRAM allocator) to RAM - the
                // non-snooping walker reads RAM, while every loader write
                // went through the PMA7 D-cache.  Band = the extra_pages
                // allocated at the top of the PSRAM alloc window
                // (bootconfig::get_top).
                {
                    // Band = everything between the final product top and
                    // sram top: all roots/L0s/stacks (product pages) plus
                    // the krn_struct source (args/RPT/XPT at sram top).
                    let sram_top = cfg.sram_start as usize + cfg.sram_size;
                    let lo = cfg.get_top() as usize;
                    if sram_top > lo {
                        wback(0x10, lo as u32, (sram_top - lo) as u32);
                    }
                }
                inv_all(0x13); // CACHE_MAP_L1_ALL
            }
            unsafe {
                // DIAG handler @0x2f01d100 (tools/diag_handler.py): dumps
                // 'T'+mcause+mepc+mtval hex over UART0, mepc+=4, mret; parks
                // after 24 dumps.  Replaces the silent redirect handler that
                // turned early fetch faults into an invisible skip loop.
                let hbase = 0x2f01d_100usize as *mut u32;
                #[rustfmt::skip]
                let handler: [u32; 75] = [
                0x34029073,
                0x2F01D2B7,
                0x7262A423,
                0x34202373,
                0x04034063,
                0x00F37313,
                0x00900293,
                0x02531A63,
                0x341022F3,
                0x14129073,
                0x00900293,
                0x14229073,
                0x14301073,
                0x105022F3,
                0xFFC2F293,
                0x34129073,
                0x2F01D2B7,
                0x7282A303,
                0x340022F3,
                0x30200073,
                0x2F01D2B7,
                0x7F82A303,
                0x01800393,
                0x00734463,
                0x00000313,
                0x00130313,
                0x7E62AC23,
                0x7012A023,
                0x70A2A223,
                0x70B2A423,
                0x70C2A623,
                0x70D2A823,
                0x70E2AA23,
                0x70F2AC23,
                0x71C2AE23,
                0x73D2A023,
                0x2038A537,
                0x05400593,
                0x00B52023,
                0x34202673,
                0x058000EF,
                0x34102673,
                0x050000EF,
                0x34302673,
                0x048000EF,
                0x00A00593,
                0x00B52023,
                0x7002A083,
                0x7042A503,
                0x7082A583,
                0x70C2A603,
                0x7102A683,
                0x7142A703,
                0x7182A783,
                0x71C2AE03,
                0x7202AE83,
                0x34102E73,
                0x004E0E13,
                0x341E1073,
                0x30200073,
                0x10500073,
                0xFFDFF06F,
                0x00800693,
                0x01C65713,
                0x00F77713,
                0x00A00E93,
                0x01D76663,
                0x05770713,
                0x0080006F,
                0x03070713,
                0x00E52023,
                0x00461613,
                0xFFF68693,
                0xFC069CE3,
                0x00008067,
                ];
                for i in 0..handler.len() {
                    hbase.add(i).write_volatile(handler[i]);
                }
            }
        }

        #[cfg(not(feature = "atsama5d27"))]
        {
            #[cfg(feature = "esp32s31")]
            unsafe {
                // Verify the kernel's own mapping before handing off: does the
                // entry point resolve, and is the early-debug UART page (which
                // the loader planted at 0xffcf0000) actually present?
                // satp is BARE at this point (vendor-style stub handoff);
                // the Sv32 root is the pid1 route the loader built (phase2).
                let l1 = (cfg.processes[0].satp & 0x3f_ffff) << 12;
                let l1_ent = *((l1 as *const u32).add(1023));
                println!("loader: kernel L1[1023] = {:#010x} (root {:08x})", l1_ent, l1);
                // Dump the first words at the kernel entry's physical address
                // (PSRAM 0x50308000 + 0x846 entry offset) to prove the
                // copied image matches the ELF (entry bytes should contain
                // b7a23820 1303e004 23a06200 = the 'N' marker prologue).
                let pa = 0x5030_8840usize;
                for off in (0..16).step_by(4) {
                    let w = unsafe { ((pa + off) as *const u32).read_volatile() };
                    println!("krn pa {:08x}: {:08x}", pa + off, w);
                }
                if l1_ent & 1 != 0 && (l1_ent >> 10) & 0x3ff != 0 {
                    let l0 = (((l1_ent >> 10) & 0x3ff_ffff) << 12) as usize;
                    for vaddr in [0xffcf0000u32, 0xffd00000u32, 0xffd00800u32, 0xfff7f000u32] {
                        let idx = ((vaddr >> 12) & 0x3ff) as usize;
                        let e = *((l0 as *const u32).add(idx));
                        println!("loader: kernel L0[{:#05x}] for {:#010x} = {:#010x}", idx, vaddr, e);
                    }
                }
                // --- CPU_APM: grant REE (S/U) access so the kernel can drive
                // peripherals. boot0 leaves region0 = flash+PSRAM with a TEE-only
                // attr and a default-DENY for unmatched REE accesses (silently
                // dropping S-mode peripheral stores). Unmatched is deny, so we
                // must keep the filter ON and add an ACTIVE allow-region:
                //   region0 (addr locked to 0x40000000..0x5fffffff): attr -> RWX
                //   region1 (peripherals): start/end/attr -> RWX  [writability probed]
                {
                    let cpu   = 0x2050_4C00usize;
                    let hp    = 0x2050_4400usize;
                    let hpmem = 0x2050_4800usize;
                    let lp    = 0x2070_6C00usize;
                    let tee   = 0x2050_4000usize;
                    let lptee = 0x2070_6800usize;
                    let rf = |b: usize, o: usize| unsafe { ((b + o) as *const u32).read_volatile() };
                    let wf = |b: usize, o: usize, v: u32| unsafe { ((b + o) as *mut u32).write_volatile(v) };
                    println!("APM pre: cpu={:#x} hp={:#x} hpmem={:#x} lp={:#x} m0={:#x}",
                        rf(cpu, 0xc4), rf(hp, 0xc4), rf(hpmem, 0xc4), rf(lp, 0xc4), rf(tee, 0));
                    // (1) The CPU_APM sits in the CPU's read path as a *mandatory
                    // policy point*: FUNC_CTRL=0 ("off") starves reads of any
                    // attribute decision and the core hangs (S-mode reads and
                    // even `csrw satp`/MMU walks died this way).  OpenSBI's
                    // esp32s31_early_init instead ENABLES it with an
                    // allow-everything region: START=0, END=0xffffffff,
                    // ATTR=0x7777 (TEE+REE0/1/2 R/W/X), FILTER_EN=1,
                    // FUNC_CTRL=0xF.
                    wf(cpu, 0x4, 0x0);
                    wf(cpu, 0x8, 0xFFFF_FFFF);
                    wf(cpu, 0xc, 0x7777);
                    wf(cpu, 0x0, 0x1);
                    wf(cpu, 0xc4, 0xF);
                    // The peripheral-side APMs: the loader used to set
                    // FUNC_CTRL=0 ("bypass", IDF-style), but ~/simple's
                    // stage-1 - the proven S-mode boot - instead OPENS the
                    // filter with an allow-everything region 0 on each
                    // block.  Every region resets REE-denied; with func=0
                    // uncertain on this stepping, do exactly what works:
                    // region0 0..0xffffffff, ATTR=0x7777 (X|W|R for all
                    // four worlds), FILTER_EN=1, FUNC_CTRL=0xF.  HRO bits
                    // clamp start/end per block (HP_MEM_APM is hardwired to
                    // 0x2F00_0000..0x2F07_FFFF). LP_APM uses the same open
                    // region so U-mode WiFi can initialize LP power controls.
                    for b in [hp, hpmem, lp] {
                        wf(b, 0x04, 0);
                        wf(b, 0x08, 0xFFFF_FFFF);
                        wf(b, 0x0c, 0x7777);
                        wf(b, 0x00, 0x1);
                        wf(b, 0xc4, 0x0F);
                    }
                    // (2) Mirrors bootloader_mem.c: every master's TEE mode
                    // register -> APM_SEC_MODE_TEE. Masters other than the HP
                    // CPU default to REE2 and "APM blocks REE0-REE2 access by
                    // default", which silently drops S-mode MMIO.
                    for i in 0..64usize {
                        wf(tee, i * 4, 0);
                    }
                    for i in 0..5usize {
                        wf(lptee, i * 4, 0);
                    }
                    // (3) TEE_SUPERVISOR_PRIV_SEL = 1 (supervisor -> machine/
                    // TEE bus class) - REQUIRED.  With the CPU_APM allow
                    // region and MAEE=1, walks/translation work, but S-class
                    // READ completions are still dropped unless the
                    // supervisor issues as TEE (JTAG-probed: an MPRV load
                    // through the kernel tables stalls at REE class and
                    // completes at TEE class).  Both cores.
                    wf(tee, 0x200, 0x3);
                    // OpenSBI itself never touches this register for Linux
                    // because the IDF chain runs S-mode code only after the
                    // bootloader has (presumably) made the equivalent setting.

                    println!("APM post: cpu={:#x} hp={:#x} hpmem={:#x} lp={:#x} m0={:#x} attr={:#x}",
                        rf(cpu, 0xc4), rf(hp, 0xc4), rf(hpmem, 0xc4), rf(lp, 0xc4),
                        rf(tee, 0x34), rf(cpu, 0xc));
                    // (4) BUS_ERR_RESP_EN on every APM: with error responses
                    // disabled (reset default), a blocked *store* is silently
                    // dropped, but a blocked *load* never gets a response and
                    // hangs the core forever.  Turning responses on converts
                    // any remaining block into a visible access fault.
                    wf(cpu, 0x11c, 0x0);
                    wf(hp, 0x154, 0x0);
                    wf(hpmem, 0x12c, 0x0);
                    wf(lp, 0x110, 0x0);
                    // (5) The per-peripheral APMs (HP_PERI0/1_PMS): every
                    // entry resets to TEE-only R/W; REE0 (S/U-mode) reads
                    // return 0 and writes are silently dropped.  Open
                    // REE0/1/2 read+write on every entry of both blocks -
                    // this is what lets the keyboard service drive the USB
                    // OTG-HS controller and the log server write UART0 from
                    // user mode.  TEE bits and the LOCK bit stay untouched.
                    {
                        let peri0 = 0x2050_5000usize; // 31 entries, 0x00-0x78
                        let peri1 = 0x2058_A000usize; // 39 entries, 0x00-0x98
                        let ree_rw = 0x6Eu32; // READ_REE0/1/2 | WRITE_REE0/1/2
                        for base in [peri0, peri1] {
                            let n = if base == peri0 { 31 } else { 39 };
                            for i in 0..n {
                                let a = base + i * 4;
                                wf(a, 0, rf(a, 0) | ree_rw);
                            }
                        }
                        println!(
                            "APM peri: opened REE R/W on {} HP_PERI0 + {} HP_PERI1 entries",
                            31, 39
                        );
                        // LP_PERI_PMS PMU entry (0x20706000 + 0x10): open
                        // REE0/1/2 R/W so the keyboard service can re-power
                        // the 480M SPLL through the PMU ties after the PMU
                        // FSM reclaims the loader's boot-time gate.  Denied
                        // PMU stores stall the bus.
                        let pmu_pms = 0x2070_6010usize;
                        wf(pmu_pms, 0, rf(pmu_pms, 0) | ree_rw);
                    }
                    // NOTE: the D-cache stays OPEN.  An earlier attempt shut
                    // it via CACHE_L1_DCACHE_CTRL.SHUT to work around an
                    // S-mode read hang, but with the shut bit set the S-mode
                    // MMU walk / instruction fetch reads stale RAM (the M-mode
                    // loader's writes live in the cache) and the kernel never
                    // starts.  With the cache open, the S-mode side hits the
                    // same lines the loader wrote.  Revisit per-region cache
                    // policy via PMA once the kernel is stable.
                    // Probe stub at PA 0x2f07ef00 (S-mode entry for the MMU-off
                    // probe): li t0,0x2038a000; addi t1,x0,'H'; sw t1,0(t0); ecall
                    unsafe {
                        let stub = 0x2f07ef00usize as *mut u32;
                        stub.write_volatile(0x2038A537);
                        stub.add(1).write_volatile(0x04800313);
                        stub.add(2).write_volatile(0x0062A023);
                        stub.add(3).write_volatile(0x0000_0073); // ecall
                    }
                    // Read every config register just written: peripheral
                    // writes have no ordering guarantee against the S-mode
                    // MMIO the kernel is about to issue, and an in-flight
                    // APM/TEE/cache-mode write makes S-mode reads racy.
                    let _ = (
                        rf(cpu, 0xc), rf(cpu, 0xc4), rf(cpu, 0x11c), rf(hp, 0x154),
                        rf(hpmem, 0x12c), rf(lp, 0x110),
                        rf(lptee, 0), rf(lptee, 4), rf(lptee, 8), rf(lptee, 0xc), rf(lptee, 0x10),
                        rf(tee, 0x200),
                    );
                }
            }
            }
            #[cfg(not(any(feature = "bao1x", feature = "esp32s31")))]
            {
                // uart mux only exists on the FPGA variant
                use utralib::generated::*;
                let mut gpio_csr = CSR::new(utra::gpio::HW_GPIO_BASE as *mut u32);
                #[cfg(not(feature = "early-printk"))]
                gpio_csr.wfo(utra::gpio::UARTSEL_UARTSEL, 1); // patch us over to a different UART for debug (1=LOG 2=APP, 0=KERNEL(hw reset default))
                #[cfg(feature = "early-printk")]
                gpio_csr.wfo(utra::gpio::UARTSEL_UARTSEL, 0); // on early printk, leave us on the kernel owning the UART
            }

            #[cfg(feature = "esp32s31")]
            println!(
                "handoff: satp={:08x} entry={:08x} sp={:08x} flags={:x}",
                cfg.processes[0].satp,
                cfg.processes[0].entrypoint,
                cfg.processes[0].sp,
                debug_resume
            );
            start_kernel(
                arg_offset,
                ip_offset,
                rpt_offset,
                xpt_offset,
                cfg.processes[0].satp,
                cfg.processes[0].entrypoint,
                cfg.processes[0].sp,
                debug_resume,
            );
        }

        #[cfg(feature = "atsama5d27")]
        unsafe {
            start_kernel(
                cfg.processes[0].sp,
                cfg.processes[0].ttbr0,
                cfg.processes[0].entrypoint,
                arg_offset,
                ip_offset,
                rpt_offset,
                xpt_offset,
                debug_resume,
            )
        }
    } else {
        #[cfg(feature = "resume")]
        unsafe {
            let backup_args: *mut [u32; 8] = BACKUP_ARGS_ADDR as *mut [u32; 8];
            #[cfg(feature = "debug-print")]
            {
                println!("Using backed up kernel args:");
                for &arg in (*backup_args).iter() {
                    println!("0x{:08x}", arg);
                }
            }
            let satp = ((*backup_args)[3] as usize) & 0x803F_FFFF | (((susres_pid as usize) & 0x1FF) << 22);
            //let satp = (*backup_args)[3];
            println!(
                "Adjusting SATP to the sures process. Was: 0x{:08x} now: 0x{:08x}",
                (*backup_args)[3],
                satp
            );

            #[cfg(not(feature = "renode-bypass"))]
            {
                use utralib::generated::*;
                let mut gpio_csr = CSR::new(utra::gpio::HW_GPIO_BASE as *mut u32);
                gpio_csr.wfo(utra::gpio::UARTSEL_UARTSEL, 0); // patch us over to a different UART for debug (1=LOG 2=APP, 0=KERNEL(default))
            }

            start_kernel(
                (*backup_args)[0] as usize,
                (*backup_args)[1] as usize,
                (*backup_args)[2] as usize,
                (*backup_args)[7] as usize,
                satp as usize,
                (*backup_args)[4] as usize,
                (*backup_args)[5] as usize,
                debug_resume,
            );
        }
        #[cfg(not(feature = "resume"))]
        panic!("Unreachable code executed");
    }
}

pub fn read_initial_config(cfg: &mut BootConfig) {
    #[cfg(feature = "esp32s31")]
    println!("loader: read_initial_config start");
    let args = cfg.args;
    let mut i = args.iter();
    let xarg = i.next().expect("couldn't read initial tag");
    #[cfg(feature = "esp32s31")]
    {
        cfg.sram_start = 0x5000_0000 as *mut usize;
        cfg.sram_size = 16 * 1024 * 1024;
    }
    // ESP32-S31 bring-up: dump the PMA aperture table (PMACFG0-15 /
    // PMAADDR0-15 = csr 0xbC0-0xbCF / 0xbD0-0xbDF).  The PSRAM identity
    // window's size/cacheability decides whether loader writes to
    // 0x50308000 / 0x50ffxxxx reach RAM at all.
    #[cfg(feature = "esp32s31")]
    unsafe {
        let mut print = |idx: usize, c: u32, a: u32| {
            println!("PMA[{:2}] cfg={:08x} addr={:08x} base={:08x} size~{:x}",
                idx, c, a, (a & 0x000f_ffff) << 2, 1 << (a.trailing_zeros().max(2) + 2));
        };
        macro_rules! rd { ($i:expr, $cc:expr, $aa:expr) => {{
            let c: u32; let a: u32;
            core::arch::asm!("csrr {0}, {1}", out(reg) c, const $cc, options(nomem, nostack));
            core::arch::asm!("csrr {0}, {1}", out(reg) a, const $aa, options(nomem, nostack));
            print($i, c, a);
        }}}
        rd!(0, 0xbc0, 0xbd0); rd!(1, 0xbc1, 0xbd1); rd!(2, 0xbc2, 0xbd2); rd!(3, 0xbc3, 0xbd3);
        rd!(4, 0xbc4, 0xbd4); rd!(5, 0xbc5, 0xbd5); rd!(6, 0xbc6, 0xbd6); rd!(7, 0xbc7, 0xbd7);
        rd!(8, 0xbc8, 0xbd8); rd!(9, 0xbc9, 0xbd9); rd!(10, 0xbca, 0xbda); rd!(11, 0xbcb, 0xbdb);
        rd!(12, 0xbcc, 0xbdc); rd!(13, 0xbcd, 0xbdd); rd!(14, 0xbce, 0xbde); rd!(15, 0xbcf, 0xbdf);
    }

    #[cfg(feature = "esp32s31")]
    println!("loader: first tag ok");
    if xarg.name != u32::from_le_bytes(*b"XArg") || xarg.size != 20 {
        panic!("XArg wasn't first tag, or was invalid size");
    }
    cfg.sram_start = xarg.data[2] as *mut usize;
    cfg.sram_size = xarg.data[3] as usize;
    // ESP32-S31: main RAM = the 16 MiB PSRAM window (writes work with the
    // corrected write path; phase2 builds the kernel tables here, and the
    // walker reads them through the same window decode - consistent by
    // construction).
    #[cfg(feature = "swap")]
    if SDBG {
        println!("XAarg // sram_start: {:x}, sram_size: {:x}", cfg.sram_start as usize, cfg.sram_size);
    }

    let mut kernel_seen = false;
    let mut init_seen = false;

    #[cfg(feature = "esp32s31")]
    println!("loader: starting tag loop");
    for tag in i {
        #[cfg(feature = "esp32s31")]
        println!("loader: tag {:08x}", tag.name);
        if tag.name == u32::from_le_bytes(*b"MREx") {
            cfg.regions = unsafe {
                slice::from_raw_parts(
                    tag.data.as_ptr() as *const MemoryRegionExtra,
                    tag.size as usize / mem::size_of::<MemoryRegionExtra>(),
                )
            };
        } else if tag.name == u32::from_le_bytes(*b"Bflg") {
            let boot_flags = tag.data[0];
            if boot_flags & 1 != 0 {
                cfg.no_copy = true;
            }
            if boot_flags & (1 << 1) != 0 {
                cfg.base_addr = core::ptr::null::<usize>();
            }
            if boot_flags & (1 << 2) != 0 {
                cfg.debug = true;
            }
        } else if tag.name == u32::from_le_bytes(*b"XKrn") {
            assert!(!kernel_seen, "kernel appears twice");
            assert!(tag.size as usize == mem::size_of::<ProgramDescription>(), "invalid XKrn size");
            kernel_seen = true;
        } else if tag.name == u32::from_le_bytes(*b"IniE") || tag.name == u32::from_le_bytes(*b"IniF") {
            assert!(tag.size >= 4, "invalid Init size");
            init_seen = true;
            cfg.init_process_count += 1;
        }
        #[cfg(feature = "swap")]
        if tag.name == u32::from_le_bytes(*b"Swap") {
            // safety: the image creator guarantees this data is aligned and initialized properly
            cfg.swap = Some(unsafe { &*(tag.data.as_ptr() as *const crate::swap::SwapDescriptor) });
        }
    }

    assert!(kernel_seen, "no kernel definition");
    assert!(init_seen, "no initial programs found");

    // ESP32-S31 memory model: PSRAM is MAIN RAM (the allocator pulls from
    // there by default - cfg.sram_* drives get_top/RPT/krn_struct), and
    // HP-SRAM becomes an extra region (loader-private structures live
    // there; the kernel can still claim specific pages via XPT).  The
    // image's XArg/MREx say the opposite (sram=HP, extra=PSRAM) because
    // of the early bring-up era; override here, and mirror the same
    // rewrite into the RAM args copy below (the staged kernel copy is
    // what the kernel parses at boot).
    #[cfg(feature = "esp32s31")]
    {
        cfg.sram_start = 0x5000_0000 as *mut usize;
        // 16 MiB pool (12.50): the old "4 MiB write-delivery extent" was an
        // artifact of the long-fixed MMU page-size bug (2<<3 landed writes
        // +0x800 off their address, so readback "dropped"); loader probes
        // now show DELIVERS at the 4/8/12/15 MiB boundaries (write + ROM
        // cc clean + readback, JTAG confirms the RAM), and the MSPI MMU
        // maps all 16 MiB (probe: 16 MiB -> 256 of the 1024 entries).
        // This also ends the demand-pager reclaim/refault churn: with a 4
        // MiB pool, alloc_page_oomable reclaimed live pages under typing
        // load (the same-VA-refault storm).
        cfg.sram_size = 0x0100_0000;
        unsafe {
            static mut S31_REGIONS: [MemoryRegionExtra; 2] = [
                MemoryRegionExtra { start: 0, length: 0, name: 0, padding: 0 },
                MemoryRegionExtra { start: 0, length: 0, name: 0, padding: 0 },
            ];
            let n = cfg.regions.len().min(2);
            for idx in 0..n {
                S31_REGIONS[idx].start = cfg.regions[idx].start;
                S31_REGIONS[idx].length = cfg.regions[idx].length;
                S31_REGIONS[idx].name = cfg.regions[idx].name;
                S31_REGIONS[idx].padding = cfg.regions[idx].padding;
            }
            if n >= 2 {
                // entry 1: PSRAM extra -> HP-SRAM extra (384 KiB usable;
                // 0x2f060000..0x2f06a000 stays outside every region =
                // loader stack, backup args, XPRIV, ROM - never claimable)
                S31_REGIONS[1].start = 0x2f00_0000;
                S31_REGIONS[1].length = 0x0006_0000;
                S31_REGIONS[1].padding = 0;
            }
            cfg.regions = &*(&raw const S31_REGIONS);
        }
        println!(
            "esp32s31 memory model: main PSRAM {:08x}+{:x}, regions: {}",
            cfg.sram_start as usize,
            cfg.sram_size,
            cfg.regions.len()
        );
        for r in cfg.regions.iter() {
            println!("  region {:08x} +{:08x}", r.start, r.length);
        }
    }
}

#[cfg(feature = "swap")]
pub fn read_swap_config(cfg: &mut BootConfig) {
    // Read in the swap arguments: should be located at beginning of the encrypted image in swap.
    let page0 = cfg.swap_hal.as_mut().unwrap().decrypt_src_page_at::<sha2_bao1x::Sha512>(0x0, None).unwrap();
    let swap_args = KernelArguments::new(page0.as_ptr() as *const usize);
    for tag in swap_args.iter() {
        if tag.name == u32::from_le_bytes(*b"IniS") {
            assert!(tag.size >= 4, "invalid Init size");
            cfg.init_process_count += 1;
        } else if tag.name == u32::from_le_bytes(*b"XArg") {
            // these are actually specified inside the `Swap` arg, this is just
            // a mirror because this argument is added by default by the image creator
            if SDBG {
                println!("Swap start: {:x}", tag.data[2]);
                println!("Swap size:  {:x}", tag.data[3]);
            }
        } else {
            println!("Unhandled argument in swap: {:x}", tag.name);
        }
    }
}

pub fn read_detached_app_config(cfg: &mut BootConfig) {
    let app_args = KernelArguments::new(
        (bao1x_api::offsets::dabao::APP_RRAM_START + bao1x_api::signatures::SIGBLOCK_LEN) as *const usize,
    );
    for tag in app_args.iter() {
        if tag.name == u32::from_le_bytes(*b"IniF") {
            assert!(tag.size >= 4, "invalid Init size");
            cfg.init_process_count += 1;
        }
    }
}

/// Checks a reserved area of RAM for a pattern with a pre-defined mathematical
/// relationship. The purpose is to detect if we have a "clean suspend", or if
/// we've rebooted from a corrupt/cold RAM state.
#[cfg(feature = "resume")]
fn check_resume(cfg: &mut BootConfig) -> (bool, bool, u32) {
    use utralib::generated::*;
    const WORDS_PER_SECTOR: usize = 128;
    const NUM_SECTORS: usize = 8;
    const WORDS_PER_PAGE: usize = PAGE_SIZE / 4;

    let suspend_marker = cfg.sram_start as usize + cfg.sram_size - GUARD_MEMORY_BYTES;
    let marker: *mut [u32; WORDS_PER_PAGE] = suspend_marker as *mut [u32; WORDS_PER_PAGE];

    let boot_seed = CSR::new(utra::seed::HW_SEED_BASE as *mut u32);
    let seed0 = boot_seed.r(utra::seed::SEED0);
    let seed1 = boot_seed.r(utra::seed::SEED1);
    let was_forced_suspend: bool = if unsafe { (*marker)[0] } != 0 { true } else { false };

    let mut clean = true;
    let mut hashbuf: [u32; WORDS_PER_SECTOR - 1] = [0; WORDS_PER_SECTOR - 1];
    let mut index: usize = 0;
    let mut pid: u32 = 0;
    for sector in 0..NUM_SECTORS {
        for i in 0..hashbuf.len() {
            hashbuf[i] = unsafe { (*marker)[index * WORDS_PER_SECTOR + i] };
        }
        // sector 0 contains the boot seeds, which we replace with our own as read out from our FPGA before
        // computing the hash it also contains the PID of the suspend/resume process manager, which we
        // need to inject into the SATP
        if sector == 0 {
            hashbuf[1] = seed0;
            hashbuf[2] = seed1;
            pid = hashbuf[3];
        }
        let hash = crate::murmur3::murmur3_32(&hashbuf, 0);
        if hash != unsafe { (*marker)[(index + 1) * WORDS_PER_SECTOR - 1] } {
            println!("* computed 0x{:08x} - stored 0x{:08x}", hash, unsafe {
                (*marker)[(index + 1) * (WORDS_PER_SECTOR) - 1]
            });
            clean = false;
        } else {
            println!("  computed 0x{:08x} - match", hash);
        }
        index += 1;
    }
    // zero out the clean suspend marker, so if something goes wrong during resume we don't try to resume
    // again
    for i in 0..WORDS_PER_PAGE {
        unsafe {
            (*marker)[i] = 0;
        }
    }

    (clean, was_forced_suspend, pid)
}

/// Clears all of RAM. This is a must for systems that have suspend-to-RAM for security.
/// It is configured to be skipped in simulation only, to accelerate the simulation times
/// since we can initialize the RAM to zero in simulation.
#[cfg(all(not(feature = "simulation-only")))]
fn clear_ram(cfg: &mut BootConfig) {
    // clear RAM on a cold boot.
    // RAM is persistent and battery-backed. This means secret material could potentially
    // stay there forever, if not explicitly cleared. This clear adds a couple seconds
    // to a cold boot, but it's probably worth it. Note that it doesn't happen on a suspend/resume.
    let ram: *mut u32 = cfg.sram_start as *mut u32;
    #[cfg(feature = "swap")]
    let clear_limit = GUARD_MEMORY_BYTES;
    #[cfg(not(feature = "swap"))]
    let clear_limit = ((4096 + core::mem::size_of::<BootConfig>()) + 4095) & !4095;
    if VDBG {
        println!("Stack clearing limit: {:x}", clear_limit);
    }
    let clear_start = HEAP_OFFSET + HEAP_LEN;
    unsafe {
        for addr in clear_start..(cfg.sram_size - clear_limit) / 4 {
            // 8k is reserved for our own stack
            ram.add(addr).write_volatile(0);
        }
    }
}

pub unsafe fn bzero<T>(mut sbss: *mut T, ebss: *mut T) {
    if VDBG {
        println!("ZERO: {:08x} - {:08x}", sbss as usize, ebss as usize);
    }
    while sbss < ebss {
        // NOTE(volatile) to prevent this from being transformed into `memclr`
        // which can create an accidental dependency on libc.
        ptr::write_volatile(sbss, mem::zeroed());
        sbss = sbss.offset(1);
    }
}

/// This function allows us to check the final loader results
/// It will print to the console the first 32 bytes of each loaded
/// region top/bottom, based upon extractions from the page table.
#[cfg(any(feature = "debug-print", feature = "swap"))]
fn check_load(cfg: &mut BootConfig) {
    let args = cfg.args;

    // This is the offset in RAM where programs are loaded from.
    println!("\n\nCHECKING LOAD");

    // Go through all Init processes and the kernel, setting up their
    // page tables and mapping memory to them.
    let mut pid = 2;
    for tag in args.iter() {
        if tag.name == u32::from_le_bytes(*b"IniE") {
            let inie = MiniElf::new(&tag);
            println!("\n\nChecking IniE region");
            inie.check(cfg, inie.load_offset as usize, pid, IniType::IniE);
            pid += 1;
        } else if tag.name == u32::from_le_bytes(*b"IniF") {
            let inif = MiniElf::new(&tag);
            println!("\n\nChecking IniF region");
            inif.check(cfg, inif.load_offset as usize, pid, IniType::IniF);
            pid += 1;
        } else if tag.name == u32::from_le_bytes(*b"IniS") {
            let inis = MiniElf::new(&tag);
            println!("\n\nChecking IniS region");
            inis.check(cfg, inis.load_offset as usize, pid, IniType::IniS);
            pid += 1;
        }
    }
}

// Install a panic handler when not running tests.
#[cfg(all(not(test), not(feature = "atsama5d27")))]
mod panic_handler {
    use core::panic::PanicInfo;
    #[panic_handler]
    fn handle_panic(_arg: &PanicInfo) -> ! {
        crate::println!("{}", _arg);
        loop {
            #[cfg(feature = "bao1x")]
            bao1x_hal::sigcheck::die_no_std();
        }
    }
}
