/* SPDX-License-Identifier: Apache-2.0 */
/* Minimal deterministic Debug regression image for VeeR EH2. */
.section .text
.option norvc
.globl _start
_start:
    addi t0, t0, 1
    addi t0, t0, 1
loop:
    addi t1, t1, 1
    jal zero, loop
