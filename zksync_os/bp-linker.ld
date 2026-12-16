OUTPUT_ARCH(riscv)
ENTRY(_start)
PHDRS { text PT_LOAD FLAGS(5); rodata PT_LOAD FLAGS(4); data PT_LOAD FLAGS(6); }
SECTIONS {
  . = 0x100;
  .text : { KEEP(*(.text.entry)) *(.text .text.*) . = ALIGN(4); } :text
  ASSERT(. <= 0x1ffff8, "code overlaps reserved exits")
  . = 0x200000;
  .rodata : { *(.rodata .rodata.*) *(.srodata .srodata.*) } :rodata
  . = ALIGN(16);
  __global_pointer$ = . + 0x800;
  .data : { *(.data .data.*) *(.sdata .sdata.*) } :data
  .bss (NOLOAD) : {
    . = ALIGN(8); __bss_start = .;
    *(.bss .bss.*) *(.sbss .sbss.*) *(COMMON)
    . = ALIGN(8); __bss_end = .;
  } :data
  ASSERT(. <= 0x800000, "data overlaps stack")
  __stack_bottom = 0x800000;
  __stack_top = 0x1000000;
  __heap_start = 0x1000000;
  __heap_end = 0x10000000;
  /DISCARD/ : { *(.comment) *(.eh_frame .eh_frame.*) }
}
