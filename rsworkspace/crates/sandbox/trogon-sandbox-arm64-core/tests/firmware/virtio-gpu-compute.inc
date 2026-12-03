.p2align 3
check_add_bias:
    mov x17, x30
    // Supply the independently compiled library directly from guest memory.
    adr x0, library_request
    str x0, [x22]
    adr x1, library_end
    sub x1, x1, x0
    mov w0, #21
    bl rpc
    str x23, [x22]
    cbnz w0, fail
    ldr x0, [x24, #8]
    mov x12, x0
    str x0, [x23, #16]
    mov w0, #8
    str w0, [x23, #40]
    str wzr, [x23, #44]
    str xzr, [x23, #48]
    adr x0, kernel_name
    ldr x0, [x0]
    str x0, [x23, #56]
    mov w0, #23
    mov w1, #64
    bl rpc
    cbnz w0, fail
    ldr x0, [x24, #8]
    str x0, [x23, #16]
    mov w0, #25
    bl empty_call
    cbnz w0, fail
    ldr x15, [x24, #8]
    str xzr, [x23, #16]
    mov x0, #64
    str x0, [x23, #24]
    mov w0, #10
    bl empty_call
    cbnz w0, fail
    ldr x13, [x24, #8]
    ldr x14, [x24, #16]
    add x14, x28, x14

    mov w0, #5
    mov x1, #0
seed:
    str w0, [x26, x1, lsl #2]
    add w0, w0, #19
    add x1, x1, #1
    cmp x1, #16
    b.ne seed
    adr x0, records
    adr x1, records_end
    add x2, x23, #40
copy_record:
    ldr x3, [x0], #8
    str x3, [x2], #8
    cmp x0, x1
    b.ne copy_record
    add x0, x23, #40
    str x15, [x0, #16]
    str x25, [x0, #40]
    str x13, [x0, #72]
    str x27, [x23, #16]
    mov x0, #2
    str x0, [x23, #24]
    sub x1, x2, x23
    mov w0, #40
    bl rpc
    cbnz w0, fail
    mov x1, #0
    mov w2, #12
verify:
    ldr w0, [x14, x1, lsl #2]
    cmp w0, w2
    b.ne fail
    add w2, w2, #19
    add x1, x1, #1
    cmp x1, #16
    b.ne verify
    adr x1, compute_msg
    bl puts
#if defined(GPU_TEST_MATRIX) || defined(GPU_TEST_TILED_MATRIX)
    b check_matrix
#endif
    ret x17

.p2align 3
records:
    .long 1, 8
    .long 3, 16
    .quad 0
    .long 4, 32, 0, 0
    .quad 0, 0
    .long 4, 32, 1, 0
    .quad 0, 0
    .long 8, 56
    .quad 4, 1, 1, 4, 1, 1
    .long 2, 8
records_end:
kernel_name: .ascii "add_bias"
compute_msg: .asciz "gpu add_bias 16\n"
.p2align 3
library_request:
    .long 0x4b4d544c, 1, 21, 7
    .quad 0, 0, 0
    .incbin GPU_TEST_LIBRARY
library_end:
#if defined(GPU_TEST_MATRIX) || defined(GPU_TEST_TILED_MATRIX)
#include "virtio-gpu-matrix.inc"
#endif
