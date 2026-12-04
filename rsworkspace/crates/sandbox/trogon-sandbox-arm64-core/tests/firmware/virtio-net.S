.section __TEXT,__text,regular,pure_instructions
.p2align 2
.globl _start
_start:
    mov x19, #0x09000000
    mov x20, #0x10000000
    add x20, x20, #4, lsl #12
    mov x21, #0x4010
    lsl x21, x21, #24
    add x21, x21, #16, lsl #12
    ldr w0, [x21]
    mov w1, #0x1af4
    movk w1, #0x1041, lsl #16
    cmp w0, w1
    b.ne fail
    str w20, [x21, #16]
    mov w0, #6
    strh w0, [x21, #4]
    ldrb w1, [x21, #0x34]
capability:
    add x2, x21, x1
    ldrb w3, [x2, #3]
    ldr w4, [x2, #8]
    add x4, x20, x4
    cmp w3, #2
    b.ne isr_cap
    mov x26, x4
    ldr w13, [x2, #16]
isr_cap:
    cmp w3, #3
    b.ne net_cap
    mov x27, x4
net_cap:
    cmp w3, #4
    b.ne next_cap
    mov x28, x4
next_cap:
    ldrb w1, [x2, #1]
    cbnz w1, capability
    ldrb w0, [x28]
    cmp w0, #2
    b.ne fail
    ldrh w0, [x28, #6]
    tbz w0, #0, fail
    strb wzr, [x20, #20]
    mov w0, #3
    strb w0, [x20, #20]
    mov w0, #1
    str w0, [x20, #8]
    str w0, [x20, #12]
    str wzr, [x20, #8]
    mov w0, #0x20
    movk w0, #1, lsl #16
    str w0, [x20, #12]
    mov w0, #11
    strb w0, [x20, #20]
    ldrb w1, [x20, #20]
    cmp w1, w0
    b.ne fail
    sub sp, sp, #1, lsl #12
    mov x22, sp
    mov w0, #0
    mov x1, x22
    bl queue
    mov w0, #1
    add x1, x22, #256
    bl queue
    ldrh w0, [x20, #30]
    madd x26, x0, x13, x26
    mov w0, #15
    strb w0, [x20, #20]
    // Receive into a guest-owned buffer. Transmit one Ethernet test frame.
    add x24, x22, #1024
    str x24, [x22]
    mov w0, #1600
    str w0, [x22, #8]
    mov w0, #2
    strh w0, [x22, #12]
    adr x1, txpacket
    str x1, [x22, #256]
    mov w0, #72
    str w0, [x22, #264]
    mov w0, #1
    strh w0, [x22, #66]
    strh w0, [x22, #322]
    adr x2, vectors
    msr VBAR_EL1, x2
    mov x2, #0x080a0000
    str wzr, [x2, #0x14]
    mov x2, #0x08000000
    mov w0, #0x12
    str w0, [x2]
    mov w0, #32
    str w0, [x2, #0x84]
    str w0, [x2, #0x104]
    mov w0, #0x40
    strb w0, [x2, #0x425]
    mov x0, #255
    msr ICC_PMR_EL1, x0
    mov x0, #1
    msr ICC_IGRPEN1_EL1, x0
    mov x14, #0
    dmb oshst
    strh w0, [x26]
    adr x1, waiting
    bl puts
wait_rx:
    msr DAIFSet, #2
    ldrh w0, [x22, #98]
    cbnz w0, ready
    wfi
    msr DAIFClr, #2
    isb
    b wait_rx
ready:
    msr DAIFClr, #2
    isb
    cbz x14, fail
    ldrh w0, [x22, #354]
    cmp w0, #1
    b.ne fail
    ldr w0, [x22, #104]
    cmp w0, #72
    b.ne fail
    ldrb w0, [x24, #10]
    cmp w0, #1
    b.ne fail
    ldrb w0, [x24, #24]
    cmp w0, #0x88
    b.ne fail
    ldrb w0, [x24, #25]
    cmp w0, #0xb5
    b.ne fail
    adr x1, receipt
    bl puts
    ldrb w0, [x24, #26]
    strb w0, [x19]
idle:
    wfi
    b idle

queue:
    strh w0, [x20, #22]
    mov w2, #4
    strh w2, [x20, #24]
    str x1, [x20, #32]
    add x2, x1, #64
    str x2, [x20, #40]
    add x2, x1, #96
    str x2, [x20, #48]
    mov w2, #1
    strh w2, [x20, #28]
    ret
puts:
    ldrb w0, [x1], #1
    cbz w0, done
    strb w0, [x19]
    b puts
done:
    ret
fail:
    mov w0, #'!'
    strb w0, [x19]
    brk #0

waiting: .asciz "net waiting\n"
receipt: .asciz "net received "
.p2align 2
txpacket:
    .space 12
    .byte 2,0,0,0,0,2, 2,0xdc,0x72,0,0,1, 0x88,0xb5
    .ascii "ping"
    .space 42

.p2align 11
vectors:
    .space 0x280
    mrs x9, ICC_IAR1_EL1
    cmp x9, #37
    b.ne fail
    ldrb w10, [x27]
    tbz w10, #0, fail
    dsb osh
    msr ICC_EOIR1_EL1, x9
    add x14, x14, #1
    eret
