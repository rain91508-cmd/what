/* SPDX-License-Identifier: Apache-2.0 */
ENTRY(_start)
/* Ibex starts fetching at boot_addr_i + 0x80; soc_tb drives boot_addr_i=0. */
MEMORY { RAM (rwx) : ORIGIN = 0x80, LENGTH = 0x1ff80 }
SECTIONS {
 .text : { *(.text.start) *(.text*) } > RAM
 .rodata : { *(.rodata*) } > RAM
 .data : { *(.data*) } > RAM
 .bss : { *(.bss*) *(COMMON) } > RAM
 . = ALIGN(16); _stack_top = ORIGIN(RAM) + LENGTH(RAM);
}
