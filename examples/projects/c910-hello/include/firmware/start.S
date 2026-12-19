    .section .text.entry
    .globl _start
_start:
    li sp, 0xf0000          # stack near top of the 1 MiB RAM at 0x0
    la t0, __bss_start
    la t1, __bss_end
1:  bgeu t0, t1, 2f
    sd zero, 0(t0)
    addi t0, t0, 8
    j 1b
2:  call main
3:  j 3b
