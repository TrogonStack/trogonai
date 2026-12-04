.text
    mov x0,#0x300000
    msr cpacr_el1,x0
    movz x14,#0x4001,lsl #16
    mov x2,#0x9000000
    ldr x5,[x14],#8
    adr x12,instruction_table
next:
    ldr x1,[x14]
    ldr x3,[x14,#8]
    ldr x4,[x14,#16]
    ldr x6,[x14,#24]
    ldr x11,[x14,#32]
    add x11,x12,x11,lsl #3
    msr fpcr,x3
    msr fpsr,x4
    msr nzcv,x6
    movi v0.16b,#0xa5
    br x11
emit:
    fmov x7,d0
    umov x8,v0.d[1]
    mrs x9,nzcv
    mrs x10,fpsr
    mov x13,#8
word7:
    strb w7,[x2]
    lsr x7,x7,#8
    subs x13,x13,#1
    b.ne word7
    mov x13,#8
word8:
    strb w8,[x2]
    lsr x8,x8,#8
    subs x13,x13,#1
    b.ne word8
    mov x13,#8
word9:
    strb w9,[x2]
    lsr x9,x9,#8
    subs x13,x13,#1
    b.ne word9
    mov x13,#8
word10:
    strb w10,[x2]
    lsr x10,x10,#8
    subs x13,x13,#1
    b.ne word10
    add x14,x14,#40
    subs x5,x5,#1
    b.ne next
done:
    wfi
    b done
.p2align 3
instruction_table:
    .inst 0x1e220020
    b emit
    .inst 0x1e230020
    b emit
    .inst 0x9e220020
    b emit
    .inst 0x9e230020
    b emit
    .inst 0x1e620020
    b emit
    .inst 0x1e630020
    b emit
    .inst 0x9e620020
    b emit
    .inst 0x9e630020
    b emit
    .inst 0x1e2203e0
    b emit
    .inst 0x1e2303e0
    b emit
    .inst 0x9e2203e0
    b emit
    .inst 0x9e2303e0
    b emit
    .inst 0x1e6203e0
    b emit
    .inst 0x1e6303e0
    b emit
    .inst 0x9e6203e0
    b emit
    .inst 0x9e6303e0
    b emit
