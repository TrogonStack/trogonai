.p2align 3
check_matrix:
    str x12, [x23, #16]
    adr x0, matrix_name
    adr x1, matrix_name_end
    sub x1, x1, x0
    str w1, [x23, #40]
    str wzr, [x23, #44]
    str xzr, [x23, #48]
    ldp x1, x2, [x0]
    stp x1, x2, [x23, #56]
    ldr x1, [x0, #16]
    str x1, [x23, #72]
    mov w0, #23
    mov w1, #80
    bl rpc
    cbnz w0, fail
    ldr x0, [x24, #8]
    str x0, [x23, #16]
    mov w0, #25
    bl empty_call
    cbnz w0, fail
    ldr x15, [x24, #8]
.macro allocate_matrix handle, address
    str xzr, [x23, #16]
    mov x0, #16384
    str x0, [x23, #24]
    mov w0, #10
    bl empty_call
    cbnz w0, fail
    ldr \handle, [x24, #8]
    ldr \address, [x24, #16]
    add \address, x28, \address
.endm
    allocate_matrix x9, x10
    allocate_matrix x11, x12
    allocate_matrix x13, x14
    // Rotating the rows of a distinct-valued matrix exercises both grid axes.
    mov w4, #0x3f800000
    mov x1, #0
matrix_left:
    add x2, x1, #1
    and x2, x2, #63
    add x2, x2, x1, lsl #6
    str w4, [x10, x2, lsl #2]
    add x1, x1, #1
    cmp x1, #64
    b.ne matrix_left
    mov x1, #0
matrix_right:
    orr w2, w4, w1
    str w2, [x12, x1, lsl #2]
    add x1, x1, #1
    cmp x1, #4096
    b.ne matrix_right
    adr x0, matrix_records
    adr x1, matrix_records_end
    add x2, x23, #40
matrix_copy:
    ldr x3, [x0], #8
    str x3, [x2], #8
    cmp x0, x1
    b.ne matrix_copy
    add x0, x23, #40
    str x15, [x0, #16]
    str x9, [x0, #40]
    str x11, [x0, #72]
    str x13, [x0, #104]
    str x27, [x23, #16]
    mov x0, #3
    str x0, [x23, #24]
    sub x1, x2, x23
    mov w0, #40
    bl rpc
    cbnz w0, fail
    mov x1, #0
matrix_verify:
    add w2, w1, #64
    and w2, w2, #4095
    orr w2, w2, w4
    ldr w0, [x14, x1, lsl #2]
    cmp w0, w2
    b.ne fail
    add x1, x1, #1
    cmp x1, #4096
    b.ne matrix_verify
    adr x1, matrix_msg
    bl puts
    ret x17
.p2align 3
matrix_records:
    .long 1, 8
    .long 3, 16
    .quad 0
    .long 4, 32, 0, 0
    .quad 0, 0
    .long 4, 32, 1, 0
    .quad 0, 0
    .long 4, 32, 2, 0
    .quad 0, 0
    .long 8, 56
#ifdef GPU_TEST_TILED_MATRIX
    .quad 4, 4, 1, 16, 16, 1
#else
    .quad 8, 8, 1, 8, 8, 1
#endif
    .long 2, 8
matrix_records_end:
#ifdef GPU_TEST_TILED_MATRIX
matrix_name: .ascii "multiply_matrices_tiled"
#else
matrix_name: .ascii "multiply_matrices"
#endif
matrix_name_end:
    .space 24 - (matrix_name_end - matrix_name)
#ifdef GPU_TEST_TILED_MATRIX
matrix_msg: .asciz "gpu multiply_matrices_tiled 4096\n"
#else
matrix_msg: .asciz "gpu multiply_matrices 4096\n"
#endif
