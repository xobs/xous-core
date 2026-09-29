// Assembled via global_asm!() (rustc/LLVM, no C preprocessor). The caller
// supplies REGBYTES and HAS_ATOMICS from the Rust target configuration.
.macro STORE reg, target
.if REGBYTES == 8
    sd \reg, \target
.else
    sw \reg, \target
.endif
.endm
.macro LOAD reg, target
.if REGBYTES == 8
    ld \reg, \target
.else
    lw \reg, \target
.endif
.endm
.macro CLEAR_RESERVATION
.if HAS_ATOMICS != 0
    sc.w.rl zero, x1, (sp)
.else
    nop
.endif
.endm

.if FPU_ENABLED != 0
.option arch, +f
.set CONTEXT_BASE, 0xff805000
.set THREAD_SHIFT, 8
.macro SAVE_FPU base
    fsw f0, 32*REGBYTES(\base)
    fsw f1, 33*REGBYTES(\base)
    fsw f2, 34*REGBYTES(\base)
    fsw f3, 35*REGBYTES(\base)
    fsw f4, 36*REGBYTES(\base)
    fsw f5, 37*REGBYTES(\base)
    fsw f6, 38*REGBYTES(\base)
    fsw f7, 39*REGBYTES(\base)
    fsw f8, 40*REGBYTES(\base)
    fsw f9, 41*REGBYTES(\base)
    fsw f10, 42*REGBYTES(\base)
    fsw f11, 43*REGBYTES(\base)
    fsw f12, 44*REGBYTES(\base)
    fsw f13, 45*REGBYTES(\base)
    fsw f14, 46*REGBYTES(\base)
    fsw f15, 47*REGBYTES(\base)
    fsw f16, 48*REGBYTES(\base)
    fsw f17, 49*REGBYTES(\base)
    fsw f18, 50*REGBYTES(\base)
    fsw f19, 51*REGBYTES(\base)
    fsw f20, 52*REGBYTES(\base)
    fsw f21, 53*REGBYTES(\base)
    fsw f22, 54*REGBYTES(\base)
    fsw f23, 55*REGBYTES(\base)
    fsw f24, 56*REGBYTES(\base)
    fsw f25, 57*REGBYTES(\base)
    fsw f26, 58*REGBYTES(\base)
    fsw f27, 59*REGBYTES(\base)
    fsw f28, 60*REGBYTES(\base)
    fsw f29, 61*REGBYTES(\base)
    fsw f30, 62*REGBYTES(\base)
    fsw f31, 63*REGBYTES(\base)
.endm
.macro RESTORE_FPU base
    flw f0, 32*REGBYTES(\base)
    flw f1, 33*REGBYTES(\base)
    flw f2, 34*REGBYTES(\base)
    flw f3, 35*REGBYTES(\base)
    flw f4, 36*REGBYTES(\base)
    flw f5, 37*REGBYTES(\base)
    flw f6, 38*REGBYTES(\base)
    flw f7, 39*REGBYTES(\base)
    flw f8, 40*REGBYTES(\base)
    flw f9, 41*REGBYTES(\base)
    flw f10, 42*REGBYTES(\base)
    flw f11, 43*REGBYTES(\base)
    flw f12, 44*REGBYTES(\base)
    flw f13, 45*REGBYTES(\base)
    flw f14, 46*REGBYTES(\base)
    flw f15, 47*REGBYTES(\base)
    flw f16, 48*REGBYTES(\base)
    flw f17, 49*REGBYTES(\base)
    flw f18, 50*REGBYTES(\base)
    flw f19, 51*REGBYTES(\base)
    flw f20, 52*REGBYTES(\base)
    flw f21, 53*REGBYTES(\base)
    flw f22, 54*REGBYTES(\base)
    flw f23, 55*REGBYTES(\base)
    flw f24, 56*REGBYTES(\base)
    flw f25, 57*REGBYTES(\base)
    flw f26, 58*REGBYTES(\base)
    flw f27, 59*REGBYTES(\base)
    flw f28, 60*REGBYTES(\base)
    flw f29, 61*REGBYTES(\base)
    flw f30, 62*REGBYTES(\base)
    flw f31, 63*REGBYTES(\base)
.endm
.else
.set CONTEXT_BASE, 0xff801000
.set THREAD_SHIFT, 7
.endif

/*
    Entry point of all programs (_start).

    It initializes DWARF call frame information, the stack pointer, the
    frame pointer (needed for closures to work in start_rust) and the global
    pointer. Then it calls _start_rust.
*/


.section .text.init, "ax"

.global _start

_start:
.if FPU_ENABLED != 0
    li      t0, 0x6000
    csrs    sstatus, t0
.endif
    la t0, _start_trap
.if ESP32S31 != 0
    // S31 S-mode requires CLIC vectored mode; direct/legacy writes trap.
    ori t0, t0, 3
.endif
    csrw stvec, t0
    andi        a7, a7, 0x2
    beq         a7, zero, coldboot

    /*
       This is the resume code. The overall strategy is to have a suspend/resume cycle
       occur within an interrupt context. Thus, at this point of the suspend/resume
       cycle (e.g. the resume half), our strategy is to restore a minimal environment which
       allows a Xous interrupt context to run, which allows the Xous return-from-interrupt
       handler to set up the remainder of the resume tasks.
    */
    // Restore a default stack pointer - used by interrupt handlers and considered temporary/smashable
    li          sp, 0xfffefff0

    // setup sie [ssoft, sext]. This corresponds to bits 1 and 9, or 0b10_0000_0010
    li          t0, 0x202
    csrw        sie, t0

    // restore the SIM with the value previously socked away by the interrupt handler routine during the suspend half
    jal         ra, _enable_all_irqs

    // set scause to simulate an interrupt's occurrence -- this makes the resume "feel like" an interrupt
    // vectored into the same routine that caused the suspend, but without having gone through the typical
    // interrupt handler mechanisms
    li          t0, 0x80000009
    csrw        scause, t0

    // this is the same path the suspend interrupt took, but we set it up manually
    // and the loader had flipped the "resume" bit, so this should bring us into the resume branch.
    j           _start_trap_rust

coldboot:
    // Registers a0-a7 still contain the kernel arguments.
    // Initialize globals, then enter the kernel main loop.
    jal x1, init
    j kmain


/*
    Trap entry point (_start_trap)

    Saves all process context into a structure that is
    mapped to each thread at 0xff801000.  Return happens
    elsewhere.
*/
.section .trap, "ax"
// S31 fetches (stvec & ~0x3f) + 4*id. Provide fixed-width vectors to the
// shared handler; other RISC-V targets enter _start_trap_common directly.
.global _start_trap

_start_trap:
.if ESP32S31 != 0
    .option push
    .option norvc
    .option norelax
    .rept 16
    j _start_trap_common
    .endr
    .option pop
.endif

_start_trap_common:
    csrw        sscratch, sp
    li          sp, CONTEXT_BASE
    STORE       x1, 0*REGBYTES(sp)  // Store x1 in the scratch field
    LOAD        x1, 1*REGBYTES(sp)  // Load current context number
    slli        x1, x1, THREAD_SHIFT
    add         sp, sp, x1          // Set $sp to CONTEXT_BASE + (current_context * THREAD_SIZE)
.if FPU_ENABLED != 0
    addi        sp, sp, -128        // Account for ProcessImpl's 128-byte header
.endif

    STORE       x1, 0*REGBYTES(sp)
    // Skip SP for now
    STORE       x3, 2*REGBYTES(sp)
    STORE       x4, 3*REGBYTES(sp)
    STORE       x5, 4*REGBYTES(sp)
    STORE       x6, 5*REGBYTES(sp)
    STORE       x7, 6*REGBYTES(sp)
    STORE       x8, 7*REGBYTES(sp)
    STORE       x9, 8*REGBYTES(sp)
    STORE       x10, 9*REGBYTES(sp)
    STORE       x11, 10*REGBYTES(sp)
    STORE       x12, 11*REGBYTES(sp)
    STORE       x13, 12*REGBYTES(sp)
    STORE       x14, 13*REGBYTES(sp)
    STORE       x15, 14*REGBYTES(sp)
    STORE       x16, 15*REGBYTES(sp)
    STORE       x17, 16*REGBYTES(sp)
    STORE       x18, 17*REGBYTES(sp)
    STORE       x19, 18*REGBYTES(sp)
    STORE       x20, 19*REGBYTES(sp)
    STORE       x21, 20*REGBYTES(sp)
    STORE       x22, 21*REGBYTES(sp)
    STORE       x23, 22*REGBYTES(sp)
    STORE       x24, 23*REGBYTES(sp)
    STORE       x25, 24*REGBYTES(sp)
    STORE       x26, 25*REGBYTES(sp)
    STORE       x27, 26*REGBYTES(sp)
    STORE       x28, 27*REGBYTES(sp)
    STORE       x29, 28*REGBYTES(sp)
    STORE       x30, 29*REGBYTES(sp)
    STORE       x31, 30*REGBYTES(sp)

    // Save SEPC
    csrr        t0, sepc
    STORE       t0, 31*REGBYTES(sp)

.if FPU_ENABLED != 0
    SAVE_FPU sp
.endif

    // Save x1, which was used to calculate the offset.  Prior to
    // calculating, it was stashed at CONTEXT_BASE.
    li          t0, CONTEXT_BASE
    LOAD        t1, 0*REGBYTES(t0)
    STORE       t1, 0*REGBYTES(sp)

    // Finally, save SP
    csrr        t0, sscratch
    STORE       t0, 1*REGBYTES(sp)

    // Restore a default stack pointer
    li          sp, 0xfffefff0

    // Note that registers $a0-$a7 still contain the arguments
    j           _start_trap_rust


/*
    Resume a context (_xous_resume_context)

    Restores all registers from a Context passed in $a0.
    Note that the SEPC and SSTATUS should be set already.
*/
.global _xous_resume_context
_xous_resume_context:
.if ESP32S31 != 0
    csrw      stval, a1
.endif
    move        sp, a0
.if FPU_ENABLED != 0
    RESTORE_FPU sp
.endif

    LOAD        x1, 0*REGBYTES(sp)
    // Clear any reservations, invalidating any atomic operations
    CLEAR_RESERVATION

    // Skip SP for now
    LOAD        x3, 2*REGBYTES(sp)
    LOAD        x4, 3*REGBYTES(sp)
    LOAD        x5, 4*REGBYTES(sp)
    LOAD        x6, 5*REGBYTES(sp)
    LOAD        x7, 6*REGBYTES(sp)
    LOAD        x8, 7*REGBYTES(sp)
    LOAD        x9, 8*REGBYTES(sp)
    LOAD        x10, 9*REGBYTES(sp)
    LOAD        x11, 10*REGBYTES(sp)
    LOAD        x12, 11*REGBYTES(sp)
    LOAD        x13, 12*REGBYTES(sp)
    LOAD        x14, 13*REGBYTES(sp)
    LOAD        x15, 14*REGBYTES(sp)
    LOAD        x16, 15*REGBYTES(sp)
    LOAD        x17, 16*REGBYTES(sp)
    LOAD        x18, 17*REGBYTES(sp)
    LOAD        x19, 18*REGBYTES(sp)
    LOAD        x20, 19*REGBYTES(sp)
    LOAD        x21, 20*REGBYTES(sp)
    LOAD        x22, 21*REGBYTES(sp)
    LOAD        x23, 22*REGBYTES(sp)
    LOAD        x24, 23*REGBYTES(sp)
    LOAD        x25, 24*REGBYTES(sp)
    LOAD        x26, 25*REGBYTES(sp)
    LOAD        x27, 26*REGBYTES(sp)
    LOAD        x28, 27*REGBYTES(sp)
    LOAD        x29, 28*REGBYTES(sp)
    LOAD        x30, 29*REGBYTES(sp)
    LOAD        x31, 30*REGBYTES(sp)

.if ESP32S31 != 0
    csrr      t0, sstatus
    andi      t0, t0, 0x100
    bnez      t0, .Lxous_resume_supervisor
    LOAD        t0, 16*REGBYTES(sp)
    csrw      sscratch, t0
    LOAD        t0, 4*REGBYTES(sp)
    li        a7, 0x0c0de007
    LOAD        x2, 1*REGBYTES(sp)
    ebreak
.Lxous_resume_supervisor:
    LOAD        t0, 4*REGBYTES(sp)
    LOAD        x2, 1*REGBYTES(sp)
    sret
.else
    // Restore SP
    LOAD        x2, 1*REGBYTES(sp)
    sret
.endif

/*
    Return from a syscall with arguments (_xous_syscall_return_result)

    Xous passes arguments in $a0-$a7, however the RISC-V calling convention
    states that only $a0 and $a1 are used.  To work around this, we pass
    a pointer to a 32-byte structure in $a0, and this function moves that
    into the registers.  It then restores the context from other registers.
*/
.global _xous_syscall_return_result
_xous_syscall_return_result:
.if ESP32S31 != 0
    csrw      stval, a2
.endif

    move        sp, a1
.if FPU_ENABLED != 0
    RESTORE_FPU sp
.endif
    LOAD        t0, 31*REGBYTES(sp)
    csrw        sepc, t0

    LOAD        x1, 0*REGBYTES(sp)
    // An atomic operation is broken up into multiple instructions.
    // A program first issues a `lr` instruction, which basically
    // raises a flag saying that an atomic operation is now live. It
    // then issues an `sc` instruction, and if the flag is still held
    // it succeeds and clears the flag.
    //
    // This flag is a bit of state within the processor, and the
    // RISC-V spec doesn't say how to access it. However, it is only
    // one bit, and we can clear the bit by performing a dummy `sc`
    // here. This will cause a failure in any atomic operation in the
    // program we're switching to.
    CLEAR_RESERVATION

    // Skip SP for now
    LOAD        x3, 2*REGBYTES(sp)
    LOAD        x4, 3*REGBYTES(sp)
    LOAD        x5, 4*REGBYTES(sp)
    LOAD        x6, 5*REGBYTES(sp)
    LOAD        x7, 6*REGBYTES(sp)
    LOAD        x8, 7*REGBYTES(sp)
    LOAD        x9, 8*REGBYTES(sp)

    // Load argument registers from the value pointed
    // to by $a0
    LOAD        a7, 7*REGBYTES(a0)
    LOAD        a6, 6*REGBYTES(a0)
    LOAD        a5, 5*REGBYTES(a0)
    LOAD        a4, 4*REGBYTES(a0)
    LOAD        a3, 3*REGBYTES(a0)
    LOAD        a2, 2*REGBYTES(a0)
    LOAD        a1, 1*REGBYTES(a0)
    LOAD        a0, 0*REGBYTES(a0)

    LOAD        x18, 17*REGBYTES(sp)
    LOAD        x19, 18*REGBYTES(sp)
    LOAD        x20, 19*REGBYTES(sp)
    LOAD        x21, 20*REGBYTES(sp)
    LOAD        x22, 21*REGBYTES(sp)
    LOAD        x23, 22*REGBYTES(sp)
    LOAD        x24, 23*REGBYTES(sp)
    LOAD        x25, 24*REGBYTES(sp)
    LOAD        x26, 25*REGBYTES(sp)
    LOAD        x27, 26*REGBYTES(sp)
    LOAD        x28, 27*REGBYTES(sp)
    LOAD        x29, 28*REGBYTES(sp)
    LOAD        x30, 29*REGBYTES(sp)
    LOAD        x31, 30*REGBYTES(sp)

    fence

.if ESP32S31 != 0
    csrr      t0, sstatus
    andi      t0, t0, 0x100
    bnez      t0, .Lxous_result_supervisor
    csrw      sscratch, a7
    LOAD        t0, 4*REGBYTES(sp)
    li        a7, 0x0c0de007
    LOAD        x2, 1*REGBYTES(sp)
    ebreak
.Lxous_result_supervisor:
    LOAD        t0, 4*REGBYTES(sp)
    LOAD        x2, 1*REGBYTES(sp)
    sret
.else
    // Restore SP
    //csrr      t0, sscratch
    LOAD        x2, 1*REGBYTES(sp)
    sret
.endif


.global flush_mmu
flush_mmu:
    sfence.vma
    ret

/*
    Endcap of valid RISC-V code, to ensure speculative reads
    past the end of the .text section to not trigger an illegal
    instuction opcode. This cap is equal to the width of a cache line,
    using the 2-byte RV32C encoding.
*/
.section .endcap, "ax"
    nop
    nop
    nop
    nop
    nop
    nop
    nop
    nop
    nop
    nop
    nop
    nop
    nop
    nop
    nop
    nop
