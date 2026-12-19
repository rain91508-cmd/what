/* SPDX-License-Identifier: Apache-2.0 */
.section .text.start,"ax",@progbits
.globl _start
_start:
    la sp, _stack_top
    la t0, message
1:
    lbu t1, 0(t0)
    beqz t1, 2f
    li t2, 0x10000000
    sb t1, 0(t2)
    addi t0, t0, 1
    j 1b
2:
    li t0, 0x20000000
    li t1, 1
    sw t1, 0(t0)
3:
    j 3b

.section .rodata
message:
    .asciz "Hello from VeeR EH2!\n"
