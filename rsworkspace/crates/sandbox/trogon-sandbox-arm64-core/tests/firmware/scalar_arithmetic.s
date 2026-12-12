.text
    mov x0, #0x300000
    msr cpacr_el1, x0
    movz x1, #0x4001, lsl #16
    mov x2, #0x9000000
    ldr x5, [x1], #8
next:
    ldr d1, [x1]
    ldr d2, [x1, #8]
    ldr x3, [x1, #16]
    ldr x4, [x1, #24]
    ldr x6, [x1, #32]
    ldr x10, [x1, #40]
    msr fpcr, x3
    msr fpsr, x4
    cmp w6, #32
    b.eq single
    cmp w10, #0
    b.eq add_double
    cmp w10, #1
    b.eq sub_double
    cmp w10, #2
    b.eq mul_double
    fdiv d0, d1, d2
    b emit
add_double:
    fadd d0, d1, d2
    b emit
sub_double:
    fsub d0, d1, d2
    b emit
mul_double:
    fmul d0, d1, d2
    b emit
single:
    cmp w10, #0
    b.eq add_single
    cmp w10, #1
    b.eq sub_single
    cmp w10, #2
    b.eq mul_single
    fdiv s0, s1, s2
    b emit
add_single:
    fadd s0, s1, s2
    b emit
sub_single:
    fsub s0, s1, s2
    b emit
mul_single:
    fmul s0, s1, s2
emit:
    fmov x7, d0
    mrs x8, fpsr
    mov x9, #8
result_byte:
    strb w7, [x2]
    lsr x7, x7, #8
    subs x9, x9, #1
    b.ne result_byte
    mov x9, #8
status_byte:
    strb w8, [x2]
    lsr x8, x8, #8
    subs x9, x9, #1
    b.ne status_byte
    add x1, x1, #48
    subs x5, x5, #1
    b.ne next
done:
    wfi
    b done
