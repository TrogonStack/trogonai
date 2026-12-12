.text
    movz x1,#0x4001,lsl #16
    movz x2,#0x4001,lsl #16
    movk x2,#0x4003
    str x2,[x1]
    add x3,x1,#4,lsl #12
    movk x2,#0x8003
    str x2,[x3,#256]
    add x4,x3,#4,lsl #12
    movz x2,#0x4000,lsl #16
    movk x2,#0x0403
    str x2,[x4]
    msr ttbr0_el1,x1
    mov x5,#0x8019
    msr tcr_el1,x5
    mov x5,#0xff
    msr mair_el1,x5
    mov x5,#1
    msr sctlr_el1,x5
    isb
    mov x0,#0
loop:
    add x0,x0,#1
    b loop
