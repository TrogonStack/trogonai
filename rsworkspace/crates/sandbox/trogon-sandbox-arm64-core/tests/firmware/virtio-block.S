.section __TEXT,__text,regular,pure_instructions
.p2align 2
.globl _start
_start:
    mov x19, #0x09000000
    mov x20, #0x10000000
    mov x21, #0x4010
    lsl x21, x21, #24
    add x21, x21, #0x8, lsl #12
    ldr w0, [x21]
    mov w1, #0x1af4
    movk w1, #0x1042, lsl #16
    cmp w0, w1
    b.ne fail
    str w20, [x21, #16]
    mov w0, #6
    strh w0, [x21, #4]
    // Follow the linked PCI capabilities to discover the doorbell and ISR.
    ldrb w1, [x21, #0x34]
    mov x26, #0
    mov x27, #0
capability:
    add x2, x21, x1
    ldrb w3, [x2, #3]
    ldr w4, [x2, #8]
    add x4, x20, x4
    cmp w3, #2
    b.ne check_isr
    mov x26, x4
check_isr:
    cmp w3, #3
    b.ne next_cap
    mov x27, x4
next_cap:
    ldrb w1, [x2, #1]
    cbnz w1, capability
    cbz x26, fail
    cbz x27, fail
    strb wzr, [x20, #20]
    mov w0, #1
    strb w0, [x20, #20]
    mov w0, #3
    strb w0, [x20, #20]
    mov w0, #1
    str w0, [x20, #0]
    ldr w1, [x20, #4]
    tbz w1, #0, fail
    str w0, [x20, #8]
    str w0, [x20, #12]
    str wzr, [x20, #8]
    mov w0, #512
    str w0, [x20, #12]
    mov w0, #11
    strb w0, [x20, #20]
    ldrb w1, [x20, #20]
    cmp w1, w0
    b.ne fail
    sub sp, sp, #2048
    mov x22, sp
    add x23, x22, #256
    add x24, x22, #512
    add x25, x22, #768
    add x28, x22, #1024
    strh wzr, [x20, #22]
    mov w0, #8
    strh w0, [x20, #24]
    str x22, [x20, #32]
    str x23, [x20, #40]
    str x24, [x20, #48]
    mov w0, #1
    strh w0, [x20, #28]
    mov w0, #15
    strb w0, [x20, #20]
    str x25, [x22]
    mov w0, #16
    str w0, [x22, #8]
    str x28, [x22, #16]
    mov w0, #512
    str w0, [x22, #24]
    add x0, x25, #32
    str x0, [x22, #32]
    mov w0, #1
    str w0, [x22, #40]
    mov w0, #2
    strh w0, [x22, #44]
    strh w0, [x22, #30]
    adr x1, irq_vectors
    msr VBAR_EL1, x1
    mov x1, #0x080a0000
    str wzr, [x1, #0x14]
    mov x1, #0x08000000
    mov w0, #0x12
    str w0, [x1]
    mov w0, #16
    str w0, [x1, #0x84]
    str w0, [x1, #0x104]
    mov w0, #0x40
    strb w0, [x1, #0x424]
    mov x0, #255
    msr ICC_PMR_EL1, x0
    mov x0, #1
    msr ICC_IGRPEN1_EL1, x0
    mov x14, #0
    mov w0, #0
    bl submit
    ldrb w0, [x28]
    cmp w0, #'D'
#ifdef COLD_DISK_RESTORE
    b.eq initialize_disk
    cmp w0, #'V'
    b.eq disk_initialized
    b fail
initialize_disk:
#else
    b.ne fail
#endif
    mov w0, #'V'
    strb w0, [x28]
    mov w0, #1
    bl submit
    mov w0, #4
    bl submit
#ifdef COLD_DISK_RESTORE
disk_initialized:
#endif
    strb wzr, [x28]
    mov w0, #0
    bl submit
    ldrb w0, [x28]
    cmp w0, #'V'
    b.ne fail
    mov w18, w0
    mov x1, #0x1000000000
    ldrb w0, [x1]
    cmp w0, #'D'
    b.ne fail
    adr x2, banner
print:
    ldrb w0, [x2], #1
    cbz w0, receive
    strb w0, [x19]
    b print
receive:
    ldr w0, [x19, #24]
    tbz w0, #4, input
    wfi
    b receive
input:
    ldrb w17, [x19]
    mov w0, #0
    bl submit
    ldrb w0, [x28]
    cmp w0, w18
    b.ne fail
    mov w0, w17
    cmp w0, #'?'
    b.eq read_disk
    cmp w0, #'='
    b.eq read_rom
    sub w0, w0, #32
    mov w18, w0
    strb w0, [x28]
    mov w0, #1
    bl submit
    mov w0, #4
    bl submit
read_disk:
    strb wzr, [x28]
    mov w0, #0
    bl submit
    ldrb w0, [x28]
    b answer
read_rom:
    mov x1, #0x1000000000
    ldrb w0, [x1]
answer:
    strb w0, [x19]
    b receive

// One available chain starts at descriptor zero. The device writes the used ring and status.
submit:
    str w0, [x25]
    mov w1, #1
    strh w1, [x22, #12]
    strh w1, [x22, #14]
    cmp w0, #4
    b.ne data_descriptor
    mov w1, #2
    strh w1, [x22, #14]
    b post
data_descriptor:
    cbnz w0, write_descriptor
    mov w1, #3
write_descriptor:
    strh w1, [x22, #28]
post:
    mov w1, #255
    strb w1, [x25, #32]
    ldrh w1, [x23, #2]
    add w1, w1, #1
    strh w1, [x23, #2]
    msr DAIFSet, #2
    add x15, x14, #1
    dmb oshst
    strh wzr, [x26]
    // The level wakes WFI with IRQs masked, then the handler consumes the completion.
    wfi
    msr DAIFClr, #2
    isb
    cmp x14, x15
    b.ne fail
    dmb oshld
    ldrh w2, [x24, #2]
    cmp w1, w2
    b.ne fail
    ldrb w2, [x25, #32]
    cbnz w2, fail
    ldrb w2, [x27]
    cbnz w2, fail
    mrs x2, ICC_HPPIR1_EL1
    cmp x2, #1023
    b.ne fail
    ret

fail:
    mov w0, #'!'
    strb w0, [x19]
    brk #0

banner: .asciz "A64 ready\nD"

.p2align 11
irq_vectors:
    .space 0x280
    mrs x9, ICC_IAR1_EL1
    cmp x9, #36
    b.ne fail
    ldrb w10, [x27]
    cmp w10, #1
    b.ne fail
    dsb osh
    msr ICC_EOIR1_EL1, x9
    add x14, x14, #1
    eret
