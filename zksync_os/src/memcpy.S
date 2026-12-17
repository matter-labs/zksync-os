// RV64I memcpy. All loads and stores are naturally aligned and lie within
// the two byte ranges, including when the alignments differ.
.section .text.memcpy,"ax"
.globl memcpy
.type memcpy,@function
memcpy:
.Lforward:
    .option push
    .option norvc
    or t0, a0, a1
    andi t0, t0, 7
    bnez t0, .Lskew
    // A multiple of eight below 256 selects a suffix directly. With
    // compressed instructions off, a load/store pair is eight code bytes.
    andi t0, a2, -249
    bnez t0, .Lwords
    add a3, a0, a2
    add a1, a1, a2
.Lshort_words:
    la t1, .Lshort_end
    sub t1, t1, a2
    jr t1
    .set .Lshort_off,-248
    .rept 31
    ld t1, .Lshort_off(a1)
    sd t1, .Lshort_off(a3)
    .set .Lshort_off,.Lshort_off+8
    .endr
.Lshort_end:
    ret

.Lskew:
    li t0, 32
    beq a2, t0, .Lmaybe_hash
    // For aligned ends, peel only the leading bytes. The two ranges
    // then have the same number of whole words and no trailing bytes.
    sltiu t0, a2, 256
    beqz t0, .Lgeneral
    add a3, a0, a2
    add a4, a1, a2
    or t0, a3, a4
    andi t0, t0, 7
    bnez t0, .Lgeneral
    andi t0, a2, 7
    add t1, a1, t0
    add t2, a0, t0
    slli t0, t0, 3
    la t3, .Lpeeled
    sub t3, t3, t0
    jr t3
    .irp off,-7,-6,-5,-4,-3,-2,-1
    lbu t0, \off(t1)
    sb t0, \off(t2)
    .endr
.Lpeeled:
    mv a1, a4
    andi a2, a2, -8
    j .Lshort_words

.Lmaybe_hash:
    andi t0, a1, 7
    bnez t0, .Lgeneral
    // Four aligned source words, destination offset d in 1..7.
    // The aligned interior starts at 8-d and ends at 32-d.
    ld t1, 0(a1)
    ld t2, 8(a1)
    ld t3, 16(a1)
    ld t4, 24(a1)
    andi t0, a0, 7
    .irp d,1,2,3,4,5,6
    li t5, \d
    beq t0, t5, .Lhash\d
    .endr
    .irp d,7,1,2,3,4,5,6
.Lhash\d:
    srli t5, t1, (8-\d)*8
    slli t6, t2, \d*8
    or t5, t5, t6
    sd t5, (8-\d)(a0)
    srli t5, t2, (8-\d)*8
    slli t6, t3, \d*8
    or t5, t5, t6
    sd t5, (16-\d)(a0)
    srli t5, t3, (8-\d)*8
    slli t6, t4, \d*8
    or t5, t5, t6
    sd t5, (24-\d)(a0)
    // Split the prefix from low to high and the suffix from high
    // to low by store width, keeping every store naturally aligned.
    .if (8-\d)&1
    sb t1, 0(a0)
    srli t1, t1, 8
    .endif
    .if (8-\d)&2
    sh t1, ((8-\d)&1)(a0)
    srli t1, t1, 16
    .endif
    .if (8-\d)&4
    sw t1, (4-\d)(a0)
    .endif
    srli t4, t4, (8-\d)*8
    .if \d&4
    sw t4, (32-\d)(a0)
    srli t4, t4, 32
    .endif
    .if \d&2
    sh t4, (32-(\d&3))(a0)
    srli t4, t4, 16
    .endif
    .if \d&1
    sb t4, 31(a0)
    .endif
    ret
    .endr
.Lgeneral:
    mv a3, a0
    add a4, a0, a2
    li a5, 8
    bltu a2, a5, .Lbytes
    // Align the destination. At entry n >= 8, so the prefix always fits.
    neg t0, a3
    andi t0, t0, 7
    beqz t0, .Lsrc
    add a1, a1, t0
    add a3, a3, t0
    slli t0, t0, 3
    la t1, .Lsrc
    sub t1, t1, t0
    jr t1
    // Each pair is eight bytes of code. Enter at the first byte to copy.
    .irp off,-7,-6,-5,-4,-3,-2,-1
    lbu t1, \off(a1)
    sb t1, \off(a3)
    .endr
.Lsrc:
    andi t0, a1, 7
    beqz t0, .Laligned
    // Copy one extra word as bytes. This puts the first aligned load
    // entirely inside the source range. The last word uses the byte tail.
    addi t1, a3, 23
    bgeu t1, a4, .Lbytes
    .irp off,0,1,2,3,4,5,6,7
    lbu t2, \off(a1)
    sb t2, \off(a3)
    .endr
    addi a1, a1, 8
    addi a3, a3, 8
    sub t1, a1, t0
    slli t0, t0, 3
    neg t2, t0
    ld t3, 0(t1)
    // SAFETY: leave at least eight source bytes for the final aligned
    // load. The two alternating registers each carry one word forward.
    addi t5, a4, -23
    bgeu a3, t5, .Lshift_one
.Lshift_pair:
    ld t4, 8(t1)
    srl a5, t3, t0
    sll a6, t4, t2
    or a5, a5, a6
    sd a5, 0(a3)
    ld t3, 16(t1)
    srl a5, t4, t0
    sll a6, t3, t2
    or a5, a5, a6
    sd a5, 8(a3)
    addi a3, a3, 16
    addi t1, t1, 16
    bltu a3, t5, .Lshift_pair
    addi t5, a4, -15
    bgeu a3, t5, .Lshift_done
.Lshift_one:
    ld t4, 8(t1)
    srl a5, t3, t0
    sll a6, t4, t2
    or a5, a5, a6
    sd a5, 0(a3)
    addi a3, a3, 8
    addi t1, t1, 8
.Lshift_done:
    srli t0, t0, 3
    add a1, t1, t0
    j .Lbytes
.Lwords:
    mv a3, a0
    add a4, a0, a2
.Laligned:
    // SAFETY: Both pointers are aligned. Each load/store pair spans eight
    // bytes of code, so the suffix copies the initial partial group.
    // Complete groups end at the destination end rounded down to a word.
    sub a2, a4, a3
    andi t0, a2, 248
    add a1, a1, t0
    add a3, a3, t0
    andi t2, a4, -8
    la t1, .Lgroup_end
    sub t1, t1, t0
    jr t1
.Lgroup:
    addi a1, a1, 256
    addi a3, a3, 256
    .irp off,-256,-248,-240,-232,-224,-216,-208,-200,-192,-184,-176,-168,-160,-152,-144,-136,-128,-120,-112,-104,-96,-88,-80,-72,-64,-56,-48,-40,-32,-24,-16,-8
    ld t1, \off(a1)
    sd t1, \off(a3)
    .endr
.Lgroup_end:
    bltu a3, t2, .Lgroup
.Lbytes:
    beq a3, a4, .Ldone
    // All callers leave at most 23 bytes. Base the loads and stores on
    // the ends so the same straight-line suffix serves every length.
    sub t0, a4, a3
    add a1, a1, t0
    slli t0, t0, 3
    la t1, .Ldone
    sub t1, t1, t0
    jr t1
    .irp off,-23,-22,-21,-20,-19,-18,-17,-16,-15,-14,-13,-12,-11,-10,-9,-8,-7,-6,-5,-4,-3,-2,-1
    lbu t1, \off(a1)
    sb t1, \off(a4)
    .endr
.Ldone:
    ret
.option pop
.size memcpy, .-memcpy

// memmove shares the forward word path for aligned left shifts. Right
// shifts with overlap must consume each group from high addresses down.
.section .text.memmove,"ax"
.globl memmove
.type memmove,@function
memmove:
    .option push
    .option norvc
    .option norelax
    beq a0, a1, .Lmove_done
    sub t0, a0, a1
    bltu t0, a2, .Lbackward
    // Disjoint or destination below source.
    j .Lforward
.Lbackward:
    add a3, a0, a2
    add a1, a1, a2
    or t0, a0, a1
    or t0, t0, a2
    andi t0, t0, 7
    bnez t0, .Lback_bytes
    // Each load/store pair takes eight bytes of code. The suffix copies
    // the last len % 256 bytes before the complete groups.
    andi t0, a2, 248
    sub a3, a3, t0
    sub a1, a1, t0
    la t1, .Lback_end
    sub t1, t1, t0
    jr t1
.Lback_group:
    addi a3, a3, -256
    addi a1, a1, -256
    .set .Lback_off,248
    .rept 32
    ld t1, .Lback_off(a1)
    sd t1, .Lback_off(a3)
    .set .Lback_off,.Lback_off-8
    .endr
.Lback_end:
    bne a3, a0, .Lback_group
.Lmove_done:
    ret
.Lback_bytes:
    lbu t1, -1(a1)
    sb t1, -1(a3)
    addi a1, a1, -1
    addi a3, a3, -1
    bne a3, a0, .Lback_bytes
    ret
    .option pop
.size memmove, .-memmove

// SAFETY: Only caller-saved registers are used. Byte stores handle the
// unaligned prefix and tail. The word loop ends at floor((dst+n)/8)*8.
.section .text.memset,"ax"
.globl memset
.type memset,@function
memset:
    .option push
    .option norvc
    add a3, a0, a2
    mv a4, a0
    andi t0, a0, 7
    beqz t0, .Lfill_aligned
.Lfill_prefix:
    beq a4, a3, .Lfill_done
    sb a1, 0(a4)
    addi a4, a4, 1
    andi t0, a4, 7
    bnez t0, .Lfill_prefix
    sub a2, a3, a4
.Lfill_aligned:
    beqz a1, .Lfill_words
    andi a1, a1, 255
    slli t0, a1, 8
    or a1, a1, t0
    slli t0, a1, 16
    or a1, a1, t0
    slli t0, a1, 32
    or a1, a1, t0
.Lfill_words:
    // With compressed instructions disabled each four-byte instruction
    // writes eight bytes. Jump into the suffix for the partial group.
    andi t0, a2, 504
    add a4, a4, t0
    srli t0, t0, 1
    andi t2, a3, -8
    la t1, .Lfill_end
    sub t1, t1, t0
    jr t1
.Lfill_full:
    addi a4, a4, 512
    .set .Lfill_offset,-512
    .rept 64
    sd a1, .Lfill_offset(a4)
    .set .Lfill_offset,.Lfill_offset+8
    .endr
.Lfill_end:
    bltu a4, t2, .Lfill_full
    beq a4, a3, .Lfill_done
.Lfill_tail:
    sb a1, 0(a4)
    addi a4, a4, 1
    bltu a4, a3, .Lfill_tail
.Lfill_done:
    ret
    .option pop
.size memset, .-memset
