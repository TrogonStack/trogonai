.section __TEXT,__text,regular,pure_instructions
.p2align 2
.globl _start
_start:
    mov x19, #0x09000000
    mov x20, #0x10000000
    add x20, x20, #8, lsl #12
    mov x21, #0x4010
    lsl x21, x21, #24
    add x21, x21, #24, lsl #12
    ldr w0, [x21]
    mov w1, #0x1af4
    movk w1, #0x1090, lsl #16
    cmp w0, w1
    b.ne fail
    // Locate the VirtIO shared-memory capability and assign a 64-bit aperture.
    ldrb w2, [x21, #0x34]
caps:
    cbz w2, fail
    add x1, x21, x2
    ldrb w0, [x1, #3]
    cmp w0, #8
    b.eq shared
    ldrb w2, [x1, #1]
    b caps
shared:
    ldrb w0, [x1, #4]
    cmp w0, #4
    b.ne fail
    ldr w0, [x1, #12]
    cbz w0, fail
    mov x28, #0x80
    lsl x28, x28, #32
    str wzr, [x21, #32]
    mov w0, #0x80
    str w0, [x21, #36]
    str w20, [x21, #16]
    mov w0, #6
    strh w0, [x21, #4]
    strb wzr, [x20, #20]
    mov w0, #3
    strb w0, [x20, #20]
    mov w0, #1
    str w0, [x20, #8]
    str w0, [x20, #12]
    mov w0, #11
    strb w0, [x20, #20]
    sub sp, sp, #1, lsl #12
    mov x22, sp
    add x23, x22, #512
    add x24, x22, #1024
    mov w0, #4
    strh w0, [x20, #24]
    str x22, [x20, #32]
    add x0, x22, #128
    str x0, [x20, #40]
    add x0, x22, #256
    str x0, [x20, #48]
    mov w0, #1
    strh w0, [x20, #28]
    mov w0, #15
    strb w0, [x20, #20]
    str x23, [x22]
    str x24, [x22, #16]
    mov w0, #1
    strh w0, [x22, #12]
    strh w0, [x22, #14]
    mov w0, #2
    strh w0, [x22, #28]
    mov w0, #384
    str w0, [x22, #24]
    mov w0, #0x544c
    movk w0, #0x4b4d, lsl #16
    str w0, [x23]
    mov w0, #1
    str w0, [x23,#4]
    mov w0, #7
    str w0, [x23,#12]
    mov w0, #1
    bl empty_call
    cbnz w0, fail
    ldr w0, [x24,#4]
    cmp w0, #256
    b.ne fail
#ifdef GPU_TEST_LIBRARY
    ldr w0, [x24,#220]
    tbz w0,#1,fail
    add x1,x20,#3,lsl #12
    ldr w0,[x1,#12]
    tbz w0,#1,fail
#endif
    mov w0, #2
    bl empty_call
    cbnz w0, fail
    mov w0, #20
    bl empty_call
    cmn w0, #95
    b.ne fail
    mov x0, #4096
    str x0, [x23,#24]
    mov w0, #10
    bl empty_call
    cbnz w0, fail
    ldr x25, [x24,#8]
    ldr x0, [x24,#16]
    add x26, x28, x0
    mov w0, #'P'
    strb w0, [x26]
    str xzr, [x23,#24]
    mov w0, #30
    bl empty_call
    cbnz w0, fail
    ldr x27, [x24,#8]
    adr x1, active
    bl puts
await_command:
    ldr w0,[x19,#24]
    tbz w0,#4,resume
    wfi
    b await_command
resume:
    ldrb w0,[x19]
    cmp w0,#'g'
    b.ne fail
    // Submit a fill over the guest's buffer, then observe it through the shared aperture.
    str x27, [x23,#16]
    mov w0, #1
    str x0, [x23,#24]
    mov w0, #22
    strh w0, [x23,#40]
    mov w0, #40
    str w0, [x23,#44]
    str x25, [x23,#48]
    str xzr, [x23,#56]
    mov x0, #1
    str x0, [x23,#64]
    mov w0, #'Z'
    str w0, [x23,#72]
    mov w0, #40
    mov w1, #80
    bl rpc
    cbnz w0, fail
    ldrb w0, [x26]
    cmp w0, #'Z'
    b.ne fail
#ifdef GPU_TEST_LIBRARY
    bl check_add_bias
#endif
    str xzr, [x23,#16]
    str xzr, [x23,#24]
    mov w0, #3
    bl empty_call
    cbnz w0, fail
    ldrb w0, [x26]
    cbnz w0, fail
    strb wzr, [x20,#20]
    mov w0,#'I'
    strb w0,[x28]
    adr x1, idle_msg
    bl puts
idle:
    ldr w0,[x19,#24]
    tbz w0,#4,echo
    wfi
    b idle
echo:
    ldrb w0,[x19]
    cmp w0,#'?'
    b.eq read_shared
    sub w0,w0,#32
    strb w0,[x28]
read_shared:
    ldrb w0,[x28]
    strb w0,[x19]
    b idle

empty_call:
    mov w1, #40
rpc:
    str w0, [x23,#8]
    str w1, [x22,#8]
    ldrh w2, [x22,#130]
    add w2, w2, #1
    strh w2, [x22,#130]
    dmb oshst
    add x0, x20,#1,lsl #12
    strh wzr, [x0]
wait_used:
    ldrh w0, [x22,#258]
    cmp w0, w2
    b.ne wait_used
    dmb oshld
    add x0,x20,#2,lsl #12
    ldrb w1,[x0]
    tbz w1,#0,fail
    ldr w0,[x24]
    ret
puts:
    ldrb w0,[x1],#1
    cbz w0,done
    strb w0,[x19]
    b puts
done:
    ret
fail:
    mov w0,#'!'
    strb w0,[x19]
    brk #0
active: .asciz "gpu active\n"
idle_msg: .asciz "gpu idle Z\n"
#ifdef GPU_TEST_LIBRARY
#include "virtio-gpu-compute.inc"
#endif
