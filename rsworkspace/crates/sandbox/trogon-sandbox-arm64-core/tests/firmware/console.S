// Assemble and link as a freestanding arm64 Mach-O executable.
.section __TEXT,__text,regular,pure_instructions
.p2align 2
.globl _start
_start:
    mov x19, #0x09000000
    adr x1, ready
    bl puts
    sub sp, sp, #16
    mov w2, #7
    str w2, [sp]
    ldr w3, [sp]
    add sp, sp, #16
    cmp w3, #7
    b.ne invalid
    mov x6, #-1
    mov x7, #3
    umulh x8, x6, x7
    cmp x8, #2
    b.ne invalid
    smulh x8, x6, x7
    cmn x8, #1
    b.ne invalid
    mov x6, #9
    mov x7, #16
    extr x8, x6, x7, #4
    lsr x7, x8, #60
    cmp x7, #9
    b.ne invalid
    and x8, x8, #15
    cmp x8, #1
    b.ne invalid
    sub sp, sp, #16
    mov x6, #19
    stlr x6, [sp]
    ldaxr x7, [sp]
    add x7, x7, #1
    stlxr w8, x7, [sp]
    cbnz w8, invalid
    ldar x7, [sp]
    cmp x7, #20
    b.ne invalid
    ldxr x7, [sp]
    clrex
    stxr w8, x6, [sp]
    cmp w8, #1
    b.ne invalid
    mov x7, #3
    ldaddal x7, x8, [sp]
    cmp x8, #20
    b.ne invalid
    mov x6, #23
    mov x7, #29
    casal x6, x7, [sp]
    cmp x6, #23
    b.ne invalid
    mov x6, #29
    mov x7, #0
    mov x8, #31
    mov x9, #37
    str xzr, [sp, #8]
    caspal x6, x7, x8, x9, [sp]
    ldp x6, x7, [sp]
    cmp x6, #31
    b.ne invalid
    cmp x7, #37
    b.ne invalid
    ldaxp x6, x7, [sp]
    stlxp w8, x7, x6, [sp]
    cbnz w8, invalid
    ldp x6, x7, [sp]
    cmp x6, #37
    b.ne invalid
    cmp x7, #31
    b.ne invalid
    add x6, sp, #8
    mov x7, #-24
    sttrb w7, [x6, #-8]
    ldtrsb x8, [x6, #-8]
    cmp x7, x8
    b.ne invalid
    add sp, sp, #16
    mov w1, #0x5678
    movk w1, #0x1234, lsl #16
    rev w2, w1
    ubfx w3, w2, #8, #8
    cmp w3, #0x34
    b.ne invalid
    stp x1, x2, [sp, #-16]!
    ldp x6, x7, [sp], #16
    cmp x6, x1
    b.ne invalid
    cmp x7, x2
    b.ne invalid
    msr DAIFClr, #3
    mrs x3, DAIF
    cmp x3, #0x300
    b.ne invalid
    mov x7, #0x3c0
    msr DAIF, x7
    mrs x7, DAIF
    cmp x7, #0x3c0
    b.ne invalid
    msr DAIF, x3
    mrs x3, CurrentEL
    cmp x3, #4
    b.ne invalid
    mrs x3, ID_AA64ISAR0_EL1
    ubfx x3, x3, #20, #4
    cmp x3, #2
    b.ne invalid
    mrs x3, MPIDR_EL1
    mov x6, #0xc0000000
    cmp x3, x6
    b.ne invalid
    mrs x3, MIDR_EL1
    mov x6, #0xf0000
    add x6, x6, #16
    cmp x3, x6
    b.ne invalid
    mrs x3, CLIDR_EL1
    cbnz x3, invalid
    mrs x3, CCSIDR_EL1
    cbnz x3, invalid
    mov x3, #2
    msr CSSELR_EL1, x3
    mrs x3, OSLSR_EL1
    cmp x3, #10
    b.ne invalid
    msr OSLAR_EL1, xzr
    mov x3, #71
    msr TPIDRRO_EL0, x3
    mov x3, #72
    msr TPIDR_EL1, x3
    msr CNTP_CVAL_EL0, xzr
    mov x3, #3
    msr CNTP_CTL_EL0, x3
    msr CNTKCTL_EL1, x3
    mov x3, #1000
    msr CNTV_TVAL_EL0, x3
    mrs x6, CNTV_TVAL_EL0
    cmp x6, #999
    b.ne invalid
    mov x3, #0x300000
    msr CPACR_EL1, x3
    isb
    adr x5, lanes
    ldr q0, [x5]
    dup v1.2d, v0.d[1]
    dup v2.2d, x1
    sub sp, sp, #32
    stp q1, q2, [sp]
    ldp x6, x7, [sp]
    cmp x6, #0x34
    b.ne invalid
    cmp x7, x6
    b.ne invalid
    ldp x6, x7, [sp, #16]
    add sp, sp, #32
    cmp x6, x1
    b.ne invalid
    cmp x7, x6
    b.ne invalid
    mov x8, #1
    dup v3.2d, x8
    ushl v4.2d, v1.2d, v3.2d
    sub sp, sp, #16
    str q4, [sp]
    ldp x6, x7, [sp], #16
    cmp x6, #0x68
    b.ne invalid
    cmp x7, x6
    b.ne invalid
    uzp1 v5.4s, v0.4s, v4.4s
    sub sp, sp, #16
    str q5, [sp]
    ldp w6, w7, [sp]
    ldp w10, w11, [sp, #8]
    add sp, sp, #16
    cmp w6, #0x12
    b.ne invalid
    cmp w7, #0x34
    b.ne invalid
    cmp w10, #0x68
    b.ne invalid
    cmp w11, w10
    b.ne invalid
    and v6.16b, v1.16b, v4.16b
    sub sp, sp, #16
    str q6, [sp]
    ldp x6, x7, [sp], #16
    cmp x6, #0x20
    b.ne invalid
    cmp x7, x6
    b.ne invalid
    cmhs v7.2d, v0.2d, v1.2d
    sub sp, sp, #16
    str q7, [sp]
    ldp x6, x7, [sp], #16
    cbnz x6, invalid
    cmn x7, #1
    b.ne invalid
    add v8.16b, v0.16b, v7.16b
    sub sp, sp, #16
    str q8, [sp]
    ldrb w6, [sp, #8]
    add sp, sp, #16
    cmp w6, #0x33
    b.ne invalid
    ext v9.16b, v0.16b, v4.16b, #8
    sub sp, sp, #16
    str q9, [sp]
    ldp x6, x7, [sp], #16
    cmp x6, #0x34
    b.ne invalid
    cmp x7, #0x68
    b.ne invalid
    fmov x7, d9
    cmp x7, #0x34
    b.ne invalid
    fmov x6, v9.d[1]
    cmp x6, #0x68
    b.ne invalid
    fmov d10, x6
    fmov v10.d[1], x7
    fmov x6, v10.d[1]
    cmp x6, #0x34
    b.ne invalid
    adr x8, lanes
    ld1 {v10.b}[1], [x8]
    fmov x6, d10
    mov w7, #0x1268
    cmp x6, x7
    b.ne invalid
    cmeq v11.8b, v0.8b, #0
    fmov x6, d11
    cmn x6, #256
    b.ne invalid
    umov x6, v0.d[1]
    cmp x6, #0x34
    b.ne invalid
    smov x6, v11.b[2]
    cmn x6, #1
    b.ne invalid
    ins v11.d[1], x6
    ins v11.d[0], v0.d[1]
    fmov x6, d11
    cmp x6, #0x34
    b.ne invalid
    uminv b12, v0.16b
    umov w6, v12.b[0]
    cbnz w6, invalid
    umaxv b12, v0.16b
    umov w6, v12.b[0]
    cmp w6, #0x34
    b.ne invalid
    addv b12, v0.16b
    umov w6, v12.b[0]
    cmp w6, #0x46
    b.ne invalid
    adr x6, interleaved
    ld4 {v12.8b, v13.8b, v14.8b, v15.8b}, [x6], #32
    umov w7, v15.b[3]
    cmp w7, #15
    b.ne invalid
    sub sp, sp, #32
    mov x8, sp
    st4 {v12.8b, v13.8b, v14.8b, v15.8b}, [x8]
    ldrb w7, [x8, #31]
    cmp w7, #31
    b.ne invalid
    add sp, sp, #32
    adr x6, interleaved
    ld1 {v12.16b, v13.16b}, [x6]
    movi v14.16b, #21
    tbl v15.16b, {v12.16b, v13.16b}, v14.16b
    umov w7, v15.b[9]
    cmp w7, #21
    b.ne invalid
    movi v14.8b, #82
    tbx v15.8b, {v12.16b, v13.16b}, v14.8b
    umov w7, v15.b[2]
    cmp w7, #21
    b.ne invalid
    shl v15.4s, v0.4s, #24
    ushr v15.4s, v15.4s, #24
    umov w7, v15.s[2]
    cmp w7, #0x34
    b.ne invalid
    movi v15.16b, #3
    sri v15.16b, v14.16b, #1
    umov w7, v15.b[0]
    cmp w7, #41
    b.ne invalid
    bl check_timer_irq
    adr x9, vectors
    msr VBAR_EL1, x9
    svc #13
    cmp x12, #73
    b.ne invalid
    sub x6, sp, #128
    msr SP_EL0, x6
    msr SPSel, #0
    mov x7, sp
    cmp x7, x6
    b.ne invalid
    mov x12, #0
    svc #13
    cmp x12, #73
    b.ne invalid
    mrs x7, SPSel
    cbnz x7, invalid
    msr SPSel, #1
    mov x13, #0
    adr x6, debug_target
    msr DBGBVR0_EL1, x6
    mov x7, #0x1e3
    msr DBGBCR0_EL1, x7
    mov x8, #0xa000
    msr MDSCR_EL1, x8
    msr DAIFClr, #8
debug_target:
    nop
    cmp x13, #0x31
    b.ne invalid
    sub sp, sp, #16
    mov x9, sp
    msr DBGWVR0_EL1, x9
    mov x7, #0x1ff3
    msr DBGWCR0_EL1, x7
    str x6, [sp]
    add sp, sp, #16
    cmp x13, #0x35
    b.ne invalid
    mov x7, #0
    svc #23
    add x7, x7, #1
    cmp x13, #0x33
    b.ne invalid
    cmp x7, #1
    b.ne invalid
    msr DAIFSet, #8
    mov x6, #0x10000
    at s1e1r, x6
    isb
    mrs x7, PAR_EL1
    and x7, x7, #0xfffffffffffff000
    cmp x7, x6
    b.ne invalid
    mrs x24, SCTLR_EL1
    orr x6, x24, #16
    msr SCTLR_EL1, x6
    isb
    adr x6, user_start
    msr ELR_EL1, x6
    msr SPSR_EL1, xzr
    eret
user_start:
    mov x6, #0x400000
    msr FPCR, x6
    mrs x7, FPCR
    cmp x7, x6
    b.ne invalid
    mov x6, #0x8000000
    msr FPSR, x6
    mrs x7, FPSR
    cmp x7, x6
    b.ne invalid
    sub sp, sp, #8
    mov x16, #0
user_stack_access:
    ldapr w7, [sp]
    ldr w7, [sp]
    cmp x16, #2
    b.ne invalid
    add sp, sp, #8
    mov x7, #37
    svc #7
    cmp x7, #38
    b.ne invalid
    svc #8
kernel_resume:
    msr SCTLR_EL1, x24
    isb
    msr PAN, #1
    mov x4, #0x1000000000
    ldrb w5, [x4]
    strb w5, [x19]
read_input:
    sub x10, sp, #256
    ldxp x11, x14, [x10]
input_status:
    ldr w2, [x19, #0x18]
    tbz w2, #4, received
    wfi
    b input_status
received:
    mrs x3, FPCR
    mov x6, #0x400000
    cmp x3, x6
    b.ne invalid
    mrs x3, FPSR
    mov x6, #0x8000000
    cmp x3, x6
    b.ne invalid
    mrs x3, PAN
    cmp x3, #0x400, lsl #12
    b.ne invalid
    stxp w12, x11, x14, [x10]
    cbnz w12, invalid
    mrs x3, CNTP_CTL_EL0
    cmp x3, #7
    b.ne invalid
    mrs x3, CNTKCTL_EL1
    cmp x3, #3
    b.ne invalid
    mrs x3, TPIDRRO_EL0
    cmp x3, #71
    b.ne invalid
    mrs x3, TPIDR_EL1
    cmp x3, #72
    b.ne invalid
    mrs x3, OSLSR_EL1
    cmp x3, #8
    b.ne invalid
    mrs x3, CSSELR_EL1
    cmp x3, #2
    b.ne invalid
    sub sp, sp, #16
    str q0, [sp]
    ldp x6, x7, [sp], #16
    cmp x6, #0x12
    b.ne invalid
    cmp x7, #0x34
    b.ne invalid
    ldrb w3, [x19]
    sub w3, w3, #32
    strb w3, [x19]
    b read_input
puts:
    ldrb w0, [x1], #1
    cbz w0, done
    strb w0, [x19]
    b puts
done:
    ret
invalid:
    brk #1
ready:
    .asciz "A64 ready\n"
.p2align 4
lanes:
    .quad 0x12, 0x34
interleaved:
    .byte 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15
    .byte 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31
.p2align 11
vectors:
    b sync
    .space 0x1fc
sync:
    mrs x11, ESR_EL1
    lsr x14, x11, #26
    cmp x14, #0x31
    b.eq breakpoint
    cmp x14, #0x35
    b.eq watchpoint
    cmp x14, #0x33
    b.eq stepped
    and x11, x11, #0xffff
    cmp x11, #23
    b.eq arm_step
    cmp x11, #13
    b.ne invalid
    mov x12, #73
    eret
breakpoint:
    msr DBGBCR0_EL1, xzr
    mov x13, x14
    eret
watchpoint:
    mrs x11, FAR_EL1
    cmp x11, x9
    b.ne invalid
    msr DBGWCR0_EL1, xzr
    mov x13, x14
    eret
arm_step:
    mov x14, #0x2001
    msr MDSCR_EL1, x14
    mrs x14, SPSR_EL1
    orr x14, x14, #0x200000
    msr SPSR_EL1, x14
    eret
stepped:
    msr MDSCR_EL1, xzr
    mov x13, x14
    eret
    .space 0x400 - (. - vectors)
from_user:
    mrs x11, SPSR_EL1
    and x11, x11, #31
    cbnz x11, invalid
    mrs x11, ESR_EL1
    lsr x14, x11, #26
    cmp x14, #0x26
    b.eq user_stack_fault
    cmp x14, #0x15
    b.ne invalid
    and x11, x11, #0xffff
    cmp x11, #8
    b.eq return_to_kernel
    cmp x11, #7
    b.ne invalid
    add x7, x7, #1
    eret
user_stack_fault:
    adr x9, user_stack_access
    add x9, x9, x16, lsl #2
    mrs x11, ELR_EL1
    cmp x11, x9
    b.ne invalid
    add x16, x16, #1
    add x11, x11, #4
    msr ELR_EL1, x11
    eret
return_to_kernel:
    adr x6, kernel_resume
    msr ELR_EL1, x6
    mov x6, #0x3c5
    msr SPSR_EL1, x6
    eret

.p2align 2
check_timer_irq:
    adr x6, timer_vectors
    msr VBAR_EL1, x6
    mov x6, #0x08000000
    mov w7, #0x12
    str w7, [x6]
    mov x6, #0x080a0000
    str wzr, [x6, #0x14]
    mov x6, #0x080b0000
    mov w7, #0x08000000
    str w7, [x6, #0x80]
    str w7, [x6, #0x100]
    mov w7, #0x40
    strb w7, [x6, #0x41b]
    mov x6, #0xff
    msr ICC_PMR_EL1, x6
    mov x6, #1
    msr ICC_IGRPEN1_EL1, x6
    mov x7, #4096
    msr CNTV_TVAL_EL0, x7
    msr CNTV_CTL_EL0, x6
    mov x8, #0
    msr DAIFClr, #2
    wfi
    msr DAIFSet, #2
    cmp x8, #27
    b.ne invalid
    ret
.p2align 11
timer_vectors:
    .space 0x280
    mrs x8, ICC_IAR1_EL1
    msr CNTV_CTL_EL0, xzr
    msr ICC_EOIR1_EL1, x8
    eret
