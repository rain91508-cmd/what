/* SPDX-License-Identifier: MIT */
ENTRY(_start)
MEMORY { ram (rwx) : ORIGIN = 0x00000000, LENGTH = 128K }
SECTIONS {
  .text : { KEEP(*(.text.start)) *(.text*) } > ram
  .rodata : { *(.rodata*) } > ram
  .data : { *(.data*) } > ram
  .bss : { *(.bss*) *(COMMON) } > ram
  . = ALIGN(16);
  __stack_top = ORIGIN(ram) + LENGTH(ram);
}
