.text
    mov x0, #0x300000
    msr cpacr_el1, x0
    movz x1, #0x4001, lsl #16
    mov x2, #0x9000000
    ldr x5, [x1], #8
next:
    ldr d1, [x1]
    ldp x3, x4, [x1, #8]
    ldr x6, [x1, #24]
    msr fpcr, x3
    msr fpsr, x4
    cmp w6, #32
    b.eq single
    fsqrt d0, d1
    b emit
single:
    fsqrt s0, s1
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
    add x1, x1, #32
    subs x5, x5, #1
    b.ne next
done:
    wfi
    b done
