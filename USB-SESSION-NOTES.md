# USB keyboard bring-up session — 2026-10-05 (continuation)

## Root causes found and fixed this session

1. **D-cache was serving fake register reads** — the HP peripheral
   window had no PMA entry, so the OTG-HS registers were read through
   stale cache lines. Every "register state" from earlier sessions was
   unreliable. Fix: loader programs PMA[11] UNCACHED RWX over
   0x20000000–0x207FFFFF (addr CSR 0x081fffff, formula
   `(base+size-4)>>2` decoded from the ROM's PMA table).
2. **UTMI fc_06 write used offset 6 in a byte-based helper** — it
   corrupted fc_01 (analog trims) and never applied `ls_par_en`. Fixed
   to 0x18; fc_01 restored to 0xF2. JTAG-verified all fc regs stick.
3. **HP_ALIVE.usb_otghs_ctrl field map decoded** (never documented
   before): bit1 = PHY_PLL_EN (default 0 — the PHY's PLL was never
   switched on), bit2 = SUSPENDM_FORCE_EN (must stay 1, else the DWC2
   suspends the PHY), bit7 = precise detection. Driver sets 1|2|7.
4. **VBUS (PrtPwr) cycle forces a fresh connect edge** — post-cycle
   HPRT latched ConSts+Ena+FS (`0x00021403` → `0x0002140d`). Removed
   from the retry loop: repeated cycling browned out the wireless
   dongle once (it self-recovered after ~10 min).

## Remaining blocker

The 60 MHz MAC clock domain is still dead: FRREM static (frozen value
tracks the HFIR reload across builds — register writes verified live),
`hfnum churn = 0` over 10k back-to-back reads, channel 0 never
dispatches (`st=0`). The connect FSM itself works (it latches on
forced edges) and the UTMI PHY is alive (self-test DTO toggles =
internal 480M PLL locks).

Applied without effect: the upstream esp-usb esp32s31 init sequence
(clear GOTGCTL.BvalidOvEn + PCGCCTL.StopPclk, TRDTIM=5, no core soft
reset — upstream never issues one during host init), HFIR=60000,
PHY_PLL_EN, SUSPENDM forced awake, CORE_SS_SCALEDOWN=0, CNNT otg20
bits 0-22 all on, USB_CLK_CTRL bits 7:0 = 0xFF, HP_SPLL_480M gate
re-set from the driver, LP_SYSTEM.usb_ctrl verified clean, ICM QoS
(no USB master port). The vendor's own clk_gate_ll confirms our gate
list is complete for everything named in the docs — the missing enable
lives in undocumented register space or the PHY→MAC clock routing
(TRM OTG chapter: "to be added later").

## Deliverable state

- 16 services boot clean (when USB DMA is not corrupting RAM).  Chat
  has NEVER been seen on the LCD - the panel was never confirmed
  working under Xous (see CORRECTION in esp32-s31-boot.md ~12.45).
- Keyboard driver retry loop active: it re-runs the reset-forced-edge
  sequence continuously and will enumerate the moment the port clock
  domain comes alive — no driver changes should be needed for that
  step, only the clock fix.
- Full findings in `esp32-s31-boot.md` §12.37–12.39 and the
  `usb_host.rs` module header.

## Resolution (2026-10-07): keyboard fully working

The 60 MHz clock domain was never dead — the frame counter and channel
dispatch came alive once the register programming matched the vendor
stack exactly.  The chain of root causes, each invisible until the one
before it was fixed:

1. **HCTSIZ.PID lives at bits [31:30]**, not the [30:29] the S31
   header documents.  `pid << 30` with values 0/1 is the working
   encoding; `pid << 29` sends DATA0 where DATA1 is intended and the
   S/G engine retries the IN forever with the RX FIFO pulsing
   (reproduced standalone in the esp-idf harness: bit30 completes all
   three control stages, bit29 hangs the data stage).
2. **HCFG.DESCSDMA (bit 23) must be set** before any transfer — the
   core is scatter/gather only and otherwise garbles every QTD-
   programmed transfer (SETUPs hit the wire malformed → XACTERR).
3. **The periodic scheduler must never be enabled while the frame
   list is garbage** — the core fetches phantom channels' QTD lists
   and latches a global AHBERR into every active channel.  (Write the
   frame list first, or leave the scheduler off: bulk-typed channels
   on the non-periodic scheduler service the interrupt IN endpoint
   fine, because a USB IN token is type-agnostic at the wire.)
4. **HCTSIZ[7:0] (SCHED_INFO) must be non-zero even for non-periodic
   channels** — per `usb_dwc_ll_hctsiz_init()`, an armed channel with
   xfersize[7:0]==0 can freeze (never dispatched).
5. **The dongle exposes TWO boot-protocol HID interfaces.**  The
   config scan must stop at the FIRST one (the real keyboard: EP1-IN,
   interrupt, MPS 8, interval 1); continuing the scan lets the second
   interface's vendor endpoints (EP2/EP4, MPS 64) overwrite the poll
   endpoint — and those never carry ordinary typing, so the channel
   NAKs forever.  Verified by fetching the config descriptor through
   the esp-usb stack: iface 0 = class 3/sub 1/proto 1 with EP1-IN@8.

With those in place: enumeration completes on every boot, the HID
channel completes transfers (XFERCOMPL|CHHLTD latched in a JTAG-
readable diagnostic word), and reports flow into the Xous keyboard
pipeline (row 9 of the qwerty map = HID usage codes; modifiers are
emitted at LEVEL each report so held-shift works; `is_shift_key()`
recognizes both the matrix shift keys and the HID 0xE1/0xE5 usages).

Dongle facts (VID 19f5 PID 2620): address 42 as assigned by the
driver, 4 interfaces, config 123 bytes; boot keyboard = iface 0,
EP1-IN MPS 8 interval 1 ms.

Operational notes:
- The kernel's `debug-print` floods the 115200 console (2.2 MB per
  200 s) and app logs are dropped (the kernel UART writes without a
  FIFO poll).  JTAG (`openocd -f board/esp32s31-builtin.cfg`) is the
  reliable observation channel; it shares pins with the LCD, so LCD
  and JTAG are mutually exclusive.
- HID polling model: single QTD (EOL+IOC), channel halts on
  completion, re-armed at the service's ~10 Hz poll cadence.  Held
  keys are fine; sub-100 ms taps can fall between polls.

## Addendum (later the same day): report-delivery model

The single-QTD-per-arm model loses letters: the device buffers exactly one
pending report per endpoint, so a press+release pair that fits between two
service polls (the loop runs ~10 Hz while the console flood drains) has its
press report overwritten by the release - the keydown never reaches Xous.
Measured: 1 of 5 letters.

Final model (delivers 10/10 at a deliberate typing rate):
- A 64-deep QTD ring (the 6-bit HCDMA index limit) at scratch+0x600, one
  report slot per descriptor at scratch+0x000, only the last QTD carries
  EOL.  One halt per 32 letters instead of per letter.
- The channel is a true INTERRUPT pipe (HCCHAR.eptype=3) dispatched by the
  periodic scheduler (HCFG.PERSCHEDENA + FRLISTEN=32, frame list with
  ch1's bit in all 32 entries, written BEFORE the scheduler is enabled).
  Earlier "periodic freeze" observations were made against the wrong
  endpoint (EP2, a vendor interface that never carries typing) and were
  meaningless.
- The service loop drains consumed descriptors by their ACTIVE bit.
  A consumed mid-ring QTD writes back as an ALL-ZERO word (it has no
  IOC/EOL flags to retain), so "not executed" is exactly "ACTIVE still
  set" - parsing with the control-path's `w0 != 0` test silently drops
  every report.
- HCINTMSK1 only implements 3 bits (XFERCOMPL|CHHLTD|AHBERR): NAK can
  never be unmasked on this core, so an idle armed channel retries
  silently - which is what makes the continuous-poll ring work.
- Reliability: ~10/10 at 2 s/letter; ~6/10 at 1 s/letter.  The residual
  fast-tap loss is consistent with the wireless link (the host now drains
  at kHz rates with a 64-deep ring, so the host is no longer the
  bottleneck).

Also this session: `tools/esp32s31_flash.py --uart` flashes over the
CP2102 UART (esptool classic reset at 921600 baud, kernel cp210x tty)
- no USB debug port needed.  Note the pyusb `cp210x://` handler detaches
the kernel driver, so don't mix the two transports in one run.

## 2026-10-07: system-integration fix (see boot notes 12.41)

The USB driver above was validated in isolation, but in the full Xous
image the system wedged before any typing could happen: the keyboard's
`sleep_ms(5)` idle pacing never returned, because the systimer IRQ -
which the ticktimer relied on for wakeups - panic-loops the esp32s31
kernel the moment it fires (scause=8 with sepc inside kernel text,
trap handler spinning in panic paths; root cause in the kernel's
IRQ-context syscall plumbing still open).  Two fixes, both in
xous-ticktimer:

- The systimer IRQ is never claimed or enabled.  Comparator matches
  are polled instead: INT_RAW (+0x68 bit0, vendor header; missing
  from the utralib SVD) latches matches regardless of INT_ENA.
  schedule_response stashes the response in PENDING_* atomics,
  stop_interrupt invalidates it on cancel.
- The esp32s31 main loop replaces `reply_and_receive_next_legacy`
  with an in-loop poll: exact kernel reply semantics replicated
  (ReturnMemory / Scalar1 / Scalar2 / Scalar5(id,args)), then
  drain-match -> return_scalar + inject RecalculateSleep -> try_receive
  -> block in kernel receive only when no wakeup is armed.  A poller
  *thread* was tried first and hit the known std::thread::spawn
  handshake wedge (boot notes 12.40) - do not resurrect it.

Verified end-to-end on the running system: full enumeration in one
pass, poll_report at ~4.8 ms cadence, and a JTAG-injected completed
QTD + 'a' report produced exactly one keydown (scratch+0x908), proving
QTD drain -> cache-coherent read -> diff -> events all work under the
real system.  With a paired keyboard the path is live; an idle
interrupt endpoint shows as "all ring QTDs ACTIVE, HCINT-OR == 0" -
NAK-retry silence, not an error.

## 2026-10-08: systemic boot crashes root-caused (RAM corruption from USB DMA)

Symptom: intermittent kills during service boot - ticktimer StorePageFault at
0x7fffc000 (its own lent name-lookup stack page, S-bit set), a corrupted
process ctx page (hardware_thread=0x35794), pid wedges.

Findings, in order of discovery:

1. Stale PAGE_TABLE_OFFSET window (kernel/src/arch/riscv/mem.rs).  The loader
   populates per-process L1 slot 511 (stack L0) directly in each process root,
   but the shared pages_l0 window child is never updated for those slots.  All
   kernel L0 accesses via the window (pagetable_entry, map_page_inner,
   reserve/unreserve, virt_to_phys, page_flags, hand_page_to_user, peek/poke)
   then touched the WRONG physical page.  Fixed esp32s31-only via l0_ptr_for():
   derive the L0 pointer from the L1 entry's physical target, gated to PSRAM
   pool pages (0x5000_0000..0x5040_0000) - which are exactly the slots where
   the window is stale.  HP-resident L0s (0x2f01xxxx, loader-mirrored window
   children) keep the window path since the kernel root cannot identity-reach
   HP-SRAM (verified: direct deref of 0x2f01b000 from S-mode faults).

2. Fault-path diagnostics (FAULTWALK in irq.rs + ENSURE-REJ in
   ensure_page_exists_inner) proved the PTE walk: ticktimer's 0x7fffc000 page
   was VALID R|W|U|A|D then lent (S set, V cleared) by ticktimer's own
   xous-names lookup (BlockingLend, SendMessage nr=16) and never returned.

3. The return never landed because send_message's queued-blocking park failed:
   activate_process_thread(tid, ppid=1, 0, ...) hit GETPROC-REJ pid=1
   reason=free - PID 1'S PROCESS-TABLE SLOT WAS Free.  Not a terminate: no
   terminate path runs for pid 1.  Something zeroed that word in
   SYSTEM_SERVICES (kernel .bss, PSRAM pool - inside the DWC2 AHB DMA window
   0x2e000000-0x53ffffff).

4. Experiment: early-return in keyboard usb_host init BEFORE any channel
   arming (after the dma-scratch map) -> ZERO corruption events, boot reached
   pid 11 (gam) with every lend/return/park clean.  Re-enabling arming
   reproduces the corruption.  CONCLUSION: the DWC2 AHB master is scribbling
   on RAM.  Prime suspect: the periodic scheduler + frame list / QTD
   descriptor chain at scratch+0x800 - a malformed descriptor lets the core
   DMA to descriptor-specified buffers anywhere in the window.  The ch0 SETUP
   transfer is also stuck (CHHLTD, no XFERCOMPL), mid-transfer with the AHB
   master live.

5. Also fixed: get_process/get_process_mut ASID check (mapping.get_pid())
   gated out on esp32s31 - satp ASID is unreliable on this SoC (S-mode satp
   writes carrying ASID are dropped).  Symptom was intermittent
   ProcessNotFound from valid process slots.

State: USB arming restored (corruption present again, by design).  Next step
for the keyboard: remove the periodic-scheduler/QTD descriptor mode entirely -
the enumerating esp-idf demo uses plain per-channel buffer DMA
(HCFG.DESCDMA=0, HCDMA=buffer) with NO frame list.  Program channels exactly
like the demo, keep HCDMA within the one scratch page, and the corruption
should vanish along with the ch0 completion issue.

# Session 2026-10-08 — enumeration works, keyboard polls

## Outcome

USB host stack fully enumerates the NuPhy dongle and arms the HID
interrupt-IN endpoint. JTAG after a clean 460 s boot (zero panics,
zero process terminations): HPRT=0x2140d (ConSts+Pwr+PrtEna, FS,
LNSTS=J), HFNUM advancing (SOF engine live), HCCHAR1=0x8a8c8808
(ChEn, IN, EP1, MPS 8, DevAddr 0x2a), HCDMA1=0x2f07e600 (S/G QTD
list). Control channel idle on the demo's list base (HCDMA0=
0x2f07e400).

## What was actually broken (root causes, in fix order)

1. **CACHE_L1 sync registers were CPU-cached.** MAP/ADDR/SIZE/CTRL
   share one 64B line; the CPU's DONE poll read its own stale cached
   copy (JTAG: CTRL=0x10/DONE in hardware while the CPU spun its
   guard). Every cache_sync was a blind timeout. Fix: loader PMA[2]
   = UNCACHED RWX over 0x2C000000-0x2C000FFF (range encoding
   `(base+size-4)>>2` = 0x0B0003FF, cfg 0xC000001D, same recipe as
   PMA[11]). ROM Cache_Sync_Addr passes the address straight through
   (no VA->PA in ROM), full-L1 writeback (SIZE=0) wedges the AXI
   fabric; targeted 64B cleans complete.
2. **Keyboard service deadlocked before its main loop.** Boot-order
   race: PID8 connects to `ticktimer-server` before PID2's main
   thread creates it; blocking Connect parks in a retry-yield spin
   that starves PID2 out of the scheduler -> permanent wedge. Fix:
   esp32s31 keyboard lazily try_connects in the idle path and spins
   ~5 ms until the server exists (services/keyboard/src/main.rs).
3. **Log-record lend path kills the sender under load.** Repeated
   crashes in DIFFERENT processes (PID3 scheduler index OOB, PID4
   same-thread-switch panic, PID8 wild jump to 0xeec, PID2 null-PC),
   always right after a LEND-S of the log record page to PID3, always
   in the heavy-logging phase. Silencing the usb_host hot logs
   (info->trace) gave the first ever 460 s run with zero panics and
   zero terminations. UNRESOLVED: the lend/return coherency bug is
   still in the kernel; any service that logs heavily can die.
4. (Earlier in the session, then REVERTED) kernel-side PTE flush
   machinery: not needed for boot (eviction suffices at runtime) and
   its slot-176 shared L0 had a one-nibble PPN typo (0xB00000CF ->
   PA 0x2C003000 instead of 0x2C000000) which MemoryInUse-panicked
   graphics+keyboard CACHE_L1 maps. Whole family reverted to HEAD;
   only PMA[2] kept.

## Still open

- Verify HID reports reach Chat (needs physical keypresses; the
  interrupt-IN poll is armed and waiting).
- The log-lend corruption (item 3) needs a real fix: heavy logging
  from any service is a crash hazard. ticktimer's late-boot null-PC
  crash in cap_base is probably the same bug.

# Session 2026-10-28 — IPC return path cleared; receiver absent on both stacks

- A 420 s current-image capture showed all 16 services booting and repeated
  borrowed-memory returns completing for every service. `return_memory`
  restores the lender PTE, `ready_thread` runs, and callers continue through
  later logging and name lookups. There is no missing lender wakeup in the
  `ReturnMemory` syscall path. The earlier "log-lend wakeup" diagnosis was
  wrong; the historical corruption was the page-table coherency family fixed
  in boot notes 12.48. Hot-path `println!` diagnostics added for this test
  were removed again.
- USB detection no longer resets continuously after a failed enable poll.
  Failure now enters `Dormant` for 300 keyboard polls (~1.5 s), and the
  PHY/core re-init runs once per retry rather than on every dormant poll.
  This avoids holding the wireless receiver in a permanent reset/PHY-reset
  loop. No VBUS cycling was added.
- Current hardware result is still `HPRT=0x00001000` after every reset:
  PrtPwr only, no ConSts, no J pull-up, no PrtEna. A freshly rebuilt
  ESP-IDF 6.2 `peripherals/usb/host/hid` reference was flashed as a
  cross-check; JTAG showed the same `HPRT=0x00001000` and idle channels.
  Thus the receiver is not currently presenting itself to either software
  stack. Further Xous transfer debugging requires physically restoring the
  receiver (unplug/replug or a real external power cycle); PrtPwr is not a
  physical VBUS cycle on this board.

## 2026-10-28 (late): enumeration complete - the blocker was VA/PA confusion

The last item above ("`HPRT=0x00001000` after every reset", "receiver not
presenting itself") is SUPERSEDED: with the register set mirrored from a JTAG
dump of the working esp-idf demo (`GOTGCTL=0`, `GAHBCFG=0x21`,
`GUSBCFG=0x3000140d`, FIFO sizes, UTMI `fc_00/01/05/06`, ALIVE `0xb0=0x2180`,
`0x24=0x0c`) the port latches `HPRT=0x00021401/09/0d` and the frame engine
runs (SOF in `GINTSTS`). No VBUS cycling is involved.

Control transfers now complete (`ch0 ok st=00000003`) and the NuPhy
(19f5:2620) enumerates to `enumeration complete, polling`. Root cause of the
long-standing `CHHLTD`-without-`XFERCOMPL`: the driver armed `HCDMA` with the
HP-SRAM address it had *requested* from `map_memory`, while the kernel had
re-backed that VA with a PSRAM page - `virt_to_phys(scratch+0x400)` =
`0x5018f000`. The core was reading uninitialized memory the CPU never wrote.

Rules the driver now follows:
1. Scratch = ordinary kernel-pool page; the number given to the core is always
   `virt_to_phys(scratch_va)`, re-checked on every activation (self-heal +
   log). Never pass a VA, never assume an identity mapping.
2. Cache coherency is done in user mode through the CACHE_L1 sync block
   (`0x2c00_0000` + `CACHE_SYNC_ADDR/SIZE/MAP/CTRL`), line granular, trigger
   issued twice with a DONE poll: write-back+invalidate before arming
   OUT/SETUP, invalidate before consuming IN data and QTD write-backs.
3. PSRAM is a valid DWC2 DMA target (window 0x2e000000-0x53ffffff). The
   "USB AHB only reaches the top HP-SRAM page" theory was an artifact of (1).

Current JTAG state after boot: `HCCHAR1=8a8c8808` (ChEn, EP1, DevAdr 8,
MPS 8, IN), `HCDMA1=50160600`, `HCINT1=0`, `HPRT=0002140d` - HID QTD ring
armed and error-free. Open item: first HID report reaching Chat; every
consumed report logs `hid qtd<n> len= raw= kd= ku=`.

## 2026-10-28 (final): keyboard input reaching Chat; two display limits characterized

Keyboard: WORKING END TO END. User typed and "Hello" appeared in the Chat input.
Chain: DWC2 scatter-gather with a physically-correct `HCDMA` (the page the CPU
really writes - see 12.59) -> line-granular CACHE_L1 sync (write-back+invalidate
before arming, invalidate before consuming) -> 64-QTD HID ring dispatched by the
S31 periodic scheduler (frame list = per-frame CHANNEL BITMASK, `HCFG.FRLISTEN`
0=8/1=16/2=32/3=64) -> boot-protocol report decode.

Second bug class fixed this pass: reports decoded but reached nobody because
`diff_report` synthesizes `RowCol{r:9, c:HID usage}` and the service mapped that
through `map_qwerty`, a Precursor matrix table with no row 9, so every event
became an empty `ScanCode`. Added `mappings/hid.rs` (HID Usage ID page 0x07,
US shifted punctuation, control chars), modifier latching from the LEVEL-style
modifier reports (keyup first, then keydown, so a shifted glyph in the same
report is already shifted), and Ctrl-<letter> -> control code (^U = Chat
newline). gam's side needed no change: it registers via `RegisterListener`
(keyboard opcode id 2) and its `Opcode::KeyboardEvent` handler unpacks up to
four scalar chars, which is the push format already in use.

Idle signature to remember: `idx=0 next=0 int=0` with `q0=80000008` (Active
still set) = the endpoint is NAKing. A wireless keyboard that is off/asleep/
unpaired produces exactly that while EP0 control traffic still succeeds,
because enumeration talks to the 2.4 GHz dongle, not the keyboard.

Display, two characterized limits (details in boot notes 12.60 + addenda):
1. NEXT_FRAME_EN (LCD_MISC bit25) was never set - the demo dump has
   LCD_MISC=0x06000018, Xous had 0x04000018. With it clear the FSM stops after
   one frame and refresh became the graphics loop's iteration rate. Now set;
   measured ~10.8 Hz free-running with `wd_trips=0`, `underruns=1`.
2. Raising refresh is blocked by memory bandwidth, and the burst lever is
   broken on this silicon: dot clock /1 (~23.2 MHz) gives ~54 Hz but latches an
   underrun on EVERY poll; /2 (~11.6 MHz, ~25 Hz) shows vertical static; and
   esp-idf's own `OUT_CONF0=0x460` (64 B beats + descriptor burst) reproduces
   the historical RAM corruption ("CPU Exception on PID 4: Instruction page
   fault of 0x7ffffdb8", then a kernel panic at kernel/src/mem.rs:377). The
   panel framebuffer sits at 0x5000_0000 - the same PSRAM the kernel executes
   from - so raising the feed rate competes with instruction fetch.
3. The horizontal offset is a boot-time constant that software cannot pin:
   re-arming per frame self-triggers on VSYNC (black panel) and, when
   rate-limited, freezes frame generation (`pump frames` stuck at 67,
   `wd_trips=0`) because a mid-stream re-arm wedges the FSM while
   NEXT_FRAME_EN is set; a saturating FIFO prefill (wait for `OUT_DSCR` to move
   off descriptor 0, then margin) still left the offset different between boots.
   The remaining lever is the AXI GDMA hardware link-switch event
   (AXI_DMA_LL_SUPPORT_TX_LINK_SWITCH=1, GDMA_LL_EVENT_TX_LINK_SWITCH) or an
   interrupt-time restart link - not the 273 Hz poll loop.

Cleanup done: the `USB_ENABLED` / `HID_PERIODIC` A/B switches and the
`jtag_puts`/`diag` console scaffold are gone; `Keyboard::usb` is now
`Option<UsbHost>` so a controller failure degrades instead of panicking.

# Session 2026-10-30 - boot fixed; then the cache-address bug in the DMA path

## The boot failure was M-mode swallowing S-mode exceptions
`KERNEL FAILURE: Exception while servicing a syscall` had nothing to do with USB.
The port's M trap entry (`loader/src/asm.rs`, `trap_park`) parked records but
never handed control to S: `mideleg`/`medeleg` did not route the CLIC-forwarded
tick timer or synchronous exceptions into S, and the forward used `sp` (the
process stack) to locate the S slot. Fix: delegate the tick and exception bits,
and forward to `stvec` through the S slot held in `xscratch`. Verified: 33
exception records, delivery counts up to 208 (one record = 208 pending IRQs while
the port preempt path waited on the log server), services demand-page
(`PEX virt 0x7fffc000 page 0x50119000 entry 0x140464c7`), and kernel handlers run.

## Two scheduler bugs, both real
1. `SysCall::SwitchTo` set `SWITCHTO_CALLER` before calling
   `activate_process_thread` and returned through `?` on failure, leaving the
   caller armed; the next `SwitchTo` hit the "called twice" assert. The arm now
   clears the caller when activation fails (kernel/src/syscall.rs).
2. kmain named `INITIAL_TID` in `SwitchTo`. The activator's contract is tid 0 =
   "any runnable thread": it takes the process's previous thread, or round-robins
   the runnable mask (`ProcessState::Ready(x)` with `x & (1 << tid)`,
   kernel/src/services.rs:1247-1262). Naming a fixed tid rejects a process whose
   initial thread is blocked while other threads are runnable - that is exactly
   the observed "process state is Ready(1000), but new thread 2 is not runnable".
Result: 0 panics, 0 skipped switches, and all 16 services log in (PIDs 2-16,
through `shellchat`). graphics-server reports `lcd: cache flushed` then
`lcd: engine started`; the framebuffer at 0x5000_0000 holds a uniform red fill
(the "50% non-zero" figure is just the RGB565 red high byte), so the panel is
being driven.

## What the scratch page reads mean
JTAG reads of PSRAM (which bypass the D-cache) showed the driver's scratch page
`pa=50161000` entirely zero: payload, control QTD list, HID ring, progress mirrors.
That reading proves nothing on its own - the page behaves as write-back cached, so a
dirty-but-unflushed store is just as invisible over JTAG as an unwritten one. (The
loader programs `pma_cfg4/5/6` as uncached RWX over 0x5010_0000-0x503F_FFFF, but the
measured behaviour of this page is cached, so those entries evidently do not take
effect for these accesses.) What does localize the problem is the milestone ladder,
written with the physical-keyed sync described below: the last marker that reaches
PSRAM is milestone 2 (meaning `kbd.init()` returned), so the service parks during
startup - the susres registration or a blocking log send - before it ever runs the
transfer code.


The cache-sync address question is now settled by measurement, and my first answer
was backwards. The engine walks the cache by PHYSICAL address. A probe that put one
store per cache line in the DMA scratch page - one pushed with a VA-keyed write-back,
one with a PA-keyed write-back, and the DONE-timeout counts on a third line - read
back over JTAG showed the PA-keyed marker present, the VA-keyed marker absent, and
zero DONE timeouts reported for both. A virtual-address request therefore completes
successfully while flushing nothing. All five transfer-path `cache_sync` calls now
pass `dma_phys`, matching the kernel's `flush_page_phys` and graphics-server's proven
`cache_flush(FB_PHYS)`. This is the strongest explanation for channels halting with
`CHHLTD` and no `XFERCOMPL`: the QTD list never left the D-cache, so the USB AHB
master read zeros from PSRAM.


## Descriptor-DMA mode is correct for this core
`HCFG = 0x0080_0200` (RESVALID=2 + DESCDMA bit23) matches the reference design:
esp-usb's own HCD (`managed_components/espressif__usb/src/hcd_dwc.c`) allocates
`xfer_desc_list` with `XFER_LIST_LEN_CTRL = 3` - one QTD per stage - and reads
back `usb_dwc_hal_chan_get_qtd_idx`. Nothing in `usb_dwc_hal.c` enables
descriptor DMA at init, so the old note that the demo "ran buffer DMA
(HCFG=0x200)" was a snapshot taken before a pipe opened. Encoding checked against
`esp_hal_usb/esp32s31/include/hal/usb_dwc_ll.h`: `out_non_iso` is
`xfer_size[16:0]`, `is_setup[24]`, `intr_cplt[25]`, `eol[26]`, `tx_status[29:28]`,
`active[31]`; the driver's `QTD_SETUP/IOC/EOL/ACTIVE` and `(w0 >> 28) & 3` status
extract match, as do `HCDMA = base & 0xFFFFFE00 | idx << 3` and
`HCTSIZ = (NTD - 1) << 8 | pid << 30`. No change needed there.

## Identity-mapping the DMA scratch is not available
HP-SRAM usable from S-mode stops at ~0x2f041fff: above that, accesses bus-fault
(`scause 0x10000007` at 0x2f046000-0x2f049000) while 0x2f041000 works, and
everything below is already taken (L0 tables, process roots, kernel L0s). So the
scratch stays a demand-paged PSRAM page, with `virt_to_phys` resolved and
re-checked on every activation.

## JTAG flashing works and needs no serial port
`openocd -f board/esp32s31-builtin.cfg -c init -c "flash write_image erase
<file> <addr> bin"` writes the full set (boot0 @0x2000, loader_presign.bin
@0x20000, xous.img @0x200000) at ~160 KiB/s. Caveat: openocd's `reset` can fail
halfway - the on-chip USB-JTAG drops during reset (`LIBUSB_ERROR_PIPE`) and the
SoC can be left in reset; recover with the CP2102 DTR/RTS dance or the board's
reset button.

Ground truth re-confirmed from MMIO while halted mid-Detect: GAHBCFG=0x21,
GUSBCFG=0x3000140d, GRXFSIZ=0x200, GNPTXFSIZ=0x01000200, HPTXFSIZ=0x00800300,
HCFG=0x00800200, HFIR=0xea60, GINTMSK=0xa3000000, HPRT=0x00021403 (connected,
powered, latched full-speed, connect-detect event pending), SNPSID=0x4f54430a.

## Enumeration reached `Running` - the blockers were outside the USB stack
The channel-0 failure was a symptom: the service never got far enough to run transfers.
Three independent system-level wedges had to be cleared, none of them in `usb_host.rs`.

1. **Cache sync must key on the physical address.** See the A/B probe above. With the five
   transfer-path `cache_sync` calls using `dma_phys`, the QTD list became visible to the
   USB AHB master and channel 0 executed: its descriptors came back with `ACTIVE` cleared
   (`0x0700_0000`, `0x0600_0000`) and the payload buffer held descriptor records
   (`09 02 …`, `21 …`) instead of zeros.
2. **A `log` send is a blocking lend, and the log server stops draining.** The milestone
   ladder flushed `mark(3)` but never `mark(4)`, with exactly one `log::info!` between
   them: the service parked inside the log call. `api/xous-api-log` sends
   `Message::new_lend(LogRecord, buf)`, and the server's own comment warns that a stalled
   reader blocks every logger. Root cause still open. The keyboard's level is now `Error`
   on this port, which removes the stall at the cost of the driver's console diagnostics -
   the JTAG mirrors replace them.
3. **The ticktimer never answers `SleepMs`.** With logging out of the way the loop ran
   ~321 polls (poll counter read over JTAG) and then froze; `kbd_sleep_ms!` had taken the
   blocking `send_message(SleepMs)` branch because the connect succeeded. Replaced on this
   port with a bounded spin plus `xous::yield_slice()` (a syscall, no IPC round-trip). The
   server side is unresolved: sleepers are never woken, which affects every service that
   sleeps, including `shellchat`.

Also open: `Susres::new` and `Llio::new` block in IPC handshakes that never complete (the
susres server logs its PID but never reaches its main loop; the keyboard now gates out its
susres registration, and llio is `None` on this port since its only uses are a commented-out
WFI override and a `vibe()` call). `shellchat` depends on neither, so it should be gated only
by the log-server and ticktimer problems.

## State reached over USB
`HCDMA0=0x50154400` (3-QTD control list; `HCTSIZ0=0x00000200`, i.e. NTD-1 = 2),
`HCCHAR0=0x0a808040`. The HID ring armed on channel 1: `HCDMA1=0x50154600`,
`HCTSIZ1=0x00003fff` (64 descriptors), `HCCHAR1=0x8a8c8808` (ChEn=1, MPS 8, IN), 64 QTDs at
page+0x600 each `0x80000008` with report buffers at page+0x000, `HCINT1=0`.
`HPRT=0x0002140d` (port reset done, `EnaChng`, enabled); phase mirror = 4 (`Running`).

## Instrumentation that worked without a console
The driver mirrors state into its own DMA scratch page and pushes it with a PA-keyed
write-back: `+0x900` = "TRAC", poll counter, phase, HPRT, GINTSTS, HCCHAR0, HCINT0, spin;
`+0x910` = "MARK", startup milestone, write counter. The page number moves between boots
(the demand pager decides), so derive it from `HCDMA0`/`HCDMA1` rather than assuming a
constant - one boot was 0x5016_1000, the next 0x5015_4000, and reading a stale page returns
another process's data.

# Session 2026-11-27 - USB keyboard restored on the interrupt-enabled system

The complete descriptor-DMA driver was still present but disabled by
`Keyboard { usb: None }`. Re-enabling it with `UsbHost::new()` was sufficient;
no further USB register, scratch-mapping, or cache changes were needed.

Hardware verification:

- EP0 completed GET_DESCRIPTOR(Device), SET_ADDRESS, both configuration
  descriptor reads, SET_CONFIGURATION, and SET_PROTOCOL without a fault.
- Channel 1 armed the 64-QTD interrupt-IN ring with the physical scratch page
  and per-frame channel bitmask.
- Live typing produced 8-byte boot reports, including press/release pairs,
  simultaneous keys, Shift+1, and Enter.
- The reports reached Chat as `key-arrive ...: echo hello, world!`; the user
  independently confirmed the keyboard works.

The keyboard service remains at `Error` log level in production. `Trace` is the
bring-up switch for per-poll and per-report diagnostics. The working VSYNC and
other interrupt paths were left unchanged; the user reports substantially
better UI responsiveness with interrupts enabled.
