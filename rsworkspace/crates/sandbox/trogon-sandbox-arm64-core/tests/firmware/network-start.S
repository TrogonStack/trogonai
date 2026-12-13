.text
.p2align 2
.global _network_start
_network_start:
    // Reserve the table above the downward-growing stack without relocating packet buffers.
    mov x9, sp
    sub x9, x9, #4096
    and x9, x9, #0xfffffffffffff000
    mov sp, x9
    mov x10, x9
    mov x11, #256
Lnetwork_clear_table:
    stp xzr, xzr, [x10], #16
    subs x11, x11, #1
    b.ne Lnetwork_clear_table
    mov x10, #0x401
    str x10, [x9]
    movk x10, #1, lsl #32
    add x10, x10, #4
    str x10, [x9, #32]
    mov x10, #0x401
    movk x10, #0x40, lsl #32
    str x10, [x9, #2048]
    mov x10, #0xff00
    msr mair_el1, x10
    mov x10, #0x19
    movk x10, #0x99, lsl #16
    movk x10, #2, lsl #32
    msr tcr_el1, x10
    msr ttbr0_el1, x9
    dsb sy
    isb
    mrs x10, sctlr_el1
    orr x10, x10, #1
    msr sctlr_el1, x10
    isb
    b _start
