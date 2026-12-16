// ip denotes the next unpaid opcode. top denotes the first unused 32-byte slot.
// A dispatch miss, including a failed bounds check, exits through 99 without
// moving either cursor or charging the rejected group. Only 31 fetches again.
// The ADD/SUB chains start with ADDS/SUBS. Loads and stores preserve carry.
.option push
.option norvc
.option norelax
.macro fee gas,native
.if (\gas * {ergs}) > 4096 || (\native + {step}) > 512
    .error "cost exceeds single dispatch bound"
.endif
.if (\gas * {ergs}) <= 2048
    addi {gas}, {gas}, -(\gas * {ergs})
.else
    li {t}, (\gas * {ergs})
    sub {gas}, {gas}, {t}
.endif
    addi {native}, {native}, -(\native + {step})
.endm
.macro need n
    addi {t}, {bottom}, (32 * \n)
    bltu {top}, {t}, 99f
.endm
.macro advance bytes=1
    addi {ip}, {ip}, \bytes
    j 31b
.endm
.macro store_u64 reg
    sd \reg, 0({top})
    sd zero, 8({top})
    sd zero, 16({top})
    sd zero, 24({top})
    addi {top}, {top}, 32
.endm
.macro landing
    bgeu {x}, {limit}, 99f
    srli {y}, {x}, 6
    slli {y}, {y}, 3
    add {y}, {y}, {bits}
    ld {y}, 0({y})
    srl {y}, {y}, {x}
    andi {y}, {y}, 1
    beqz {y}, 99f
    add {x}, {x}, {code}
    lbu {y}, 0({x})
    li {t}, 0x5b
    bne {y}, {t}, 99f
.endm

// Both high bits must be clear after subtracting one worst-case charge.
// A small balance wraps high and hands this step back to regular dispatch.
li {t}, 4096
sub {gas}, {gas}, {t}
addi {native}, {native}, -512
lla {table}, 20f
j 32f
.pushsection .rodata.stack_dispatch,"a"
.balign 8
20:
    .dword 99f, 43f, 99f, 60f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 48f, 48f, 99f, 99f, 45f, 44f, 50f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 35f, 62f, 63f, 99f, 99f, 99f, 40f, 41f
    .dword 99f, 99f, 99f, 39f, 99f, 99f, 99f, 36f
    .dword 37f, 38f, 99f, 61f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 65f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 64f
    .dword 200f, 201f, 202f, 203f, 204f, 205f, 206f, 207f
    .dword 208f, 209f, 210f, 211f, 212f, 213f, 214f, 215f
    .dword 216f, 217f, 218f, 219f, 220f, 221f, 222f, 223f
    .dword 224f, 225f, 226f, 227f, 228f, 229f, 230f, 231f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
    .dword 99f, 99f, 99f, 99f, 99f, 99f, 99f, 99f
.popsection

31:
32:
    bgeu {ip}, {end}, 98f
    lbu {op}, 0({ip})
    or {t}, {gas}, {native}
    bltz {t}, 99f
    slli {t}, {op}, 3
    add {t}, {t}, {table}
    ld {t}, 0({t})
    jr {t}

35: // POP
    beq {top}, {bottom}, 99f
    fee 2,30
    addi {top}, {top}, -32
    advance

36: // PUSH0
    bgeu {top}, {cap}, 99f
    fee 2,40
    store_u64 zero
    advance

37: // PUSH1
    bgeu {top}, {cap}, 99f
    addi {x}, {ip}, 1
    bgeu {x}, {end}, 99f
    lbu {x}, 1({ip})
    li {t}, 1
    bne {x}, {t}, 57f
    addi {t}, {ip}, 7
    bgeu {t}, {end}, 57f
    .irp i,2,4
    lbu {t}, \i({ip})
    li {y}, 0x60
    bne {t}, {y}, 57f
    .endr
    lbu {t}, 3({ip})
    bne {t}, {x}, 57f
    lbu {t}, 6({ip})
    li {y}, 0x1b
    bne {t}, {y}, 57f
    lbu {t}, 7({ip})
    li {y}, 3
    bne {t}, {y}, 57f
    addi {t}, {top}, 96
    bltu {cap}, {t}, 99f
    // PUSH1 1, PUSH1 1, PUSH1 width, SHL, SUB
    fee 15,430
    lbu {x}, 5({ip})
    li {y}, -1
    sll {z}, {y}, {x}
    not {z}, {z}
    srli {x}, {x}, 6
    sd zero, 8({top})
    sd zero, 16({top})
    sd zero, 24({top})
    mv {w}, {top}
54:
    beqz {x}, 55f
    sd {y}, 0({w})
    addi {w}, {w}, 8
    addi {x}, {x}, -1
    j 54b
55:
    sd {z}, 0({w})
    addi {top}, {top}, 32
    advance 8
57:
    addi {t}, {ip}, 2
    bgeu {t}, {end}, 69f
    lbu {z}, 2({ip})
    li {y}, 1
    beq {y}, {z}, 68f
    addi {y}, {z}, -129
    sltiu {t}, {y}, 15
    beqz {t}, 69f
    addi {t}, {ip}, 3
    bgeu {t}, {end}, 69f
    lbu {t}, 3({ip})
    li {z}, 1
    bne {t}, {z}, 69f
    addi {t}, {top}, 64
    bltu {cap}, {t}, 99f
    slli {y}, {y}, 5
    sub {t}, {top}, {bottom}
    bgeu {y}, {t}, 99f
    sub {y}, {top}, {y}
    // PUSH1, DUP2..DUP16, ADD
    fee 9,180
    addi {top}, {top}, 32
    addi {ip}, {ip}, 1
    j 70f
68:
    beq {top}, {bottom}, 99f
    // PUSH1, ADD
    fee 6,110
    mv {y}, {top}
70:
    ld {t}, -32({y})
    .insn r 0x2b, 2, 0, {z}, {t}, {x}
    sd {z}, -32({top})
    .irp i,-24,-16,-8
    ld {t}, \i({y})
    .insn r 0x2b, 2, 1, {z}, {t}, zero
    sd {z}, \i({top})
    .endr
    advance 3
69:
    fee 3,50
    store_u64 {x}
    advance 2

38: // PUSH2
    bgeu {top}, {cap}, 99f
    addi {x}, {ip}, 2
    bgeu {x}, {end}, 99f
    lbu {x}, 1({ip})
    lbu {y}, 2({ip})
    slli {x}, {x}, 8
    or {x}, {x}, {y}
    addi {y}, {ip}, 3
    bgeu {y}, {end}, 53f
    lbu {z}, 3({ip})
    li {y}, 0x57
    beq {y}, {z}, 51f
    li {y}, 0x56
    bne {y}, {z}, 53f
    landing
    // PUSH2, JUMP, JUMPDEST
    fee 12,190
    addi {ip}, {x}, 1
    j 31b
51: // PUSH2 JUMPI
    beq {top}, {bottom}, 99f
    ld {t}, -32({top})
    ld {y}, -24({top})
    ld {z}, -16({top})
    ld {w}, -8({top})
    or {t}, {t}, {y}
    or {z}, {z}, {w}
    or {t}, {t}, {z}
    beqz {t}, 52f
    landing
    // PUSH2, taken JUMPI, JUMPDEST
    fee 14,230
    addi {ip}, {x}, 1
    addi {top}, {top}, -32
    j 31b
52:
    // PUSH2, untaken JUMPI
    fee 13,180
    addi {top}, {top}, -32
    advance 4
53:
    fee 3,60
    store_u64 {x}
    advance 3

39: // JUMPDEST
    fee 1,30
    advance

40: // JUMP
    beq {top}, {bottom}, 99f
    ld {x}, -32({top})
    ld {y}, -24({top})
    ld {z}, -16({top})
    ld {w}, -8({top})
    or {y}, {y}, {z}
    or {y}, {y}, {w}
    bnez {y}, 99f
    landing
    // JUMP, JUMPDEST
    fee 9,110
    addi {ip}, {x}, 1
    addi {top}, {top}, -32
    j 31b

41: // JUMPI
    need 2
    ld {x}, -64({top})
    ld {y}, -56({top})
    ld {z}, -48({top})
    ld {w}, -40({top})
    or {x}, {x}, {y}
    or {z}, {z}, {w}
    or {x}, {x}, {z}
    beqz {x}, 42f
    ld {x}, -32({top})
    ld {y}, -24({top})
    ld {z}, -16({top})
    ld {w}, -8({top})
    or {y}, {y}, {z}
    or {y}, {y}, {w}
    bnez {y}, 99f
    landing
    // Taken JUMPI, JUMPDEST
    fee 11,150
    addi {ip}, {x}, 1
    addi {top}, {top}, -64
    j 31b
42:
    fee 10,100
    addi {top}, {top}, -64
    advance

43: // ADD
    need 2
    fee 3,40
    .irp i,-64,-56,-48,-40
    ld {x}, \i({top})
    ld {y}, (\i+32)({top})
    .if \i == -64
    .insn r 0x2b, 2, 0, {z}, {x}, {y}
    .else
    .insn r 0x2b, 2, 1, {z}, {x}, {y}
    .endif
    sd {z}, \i({top})
    .endr
    addi {top}, {top}, -32
    advance

44: // ISZERO
    beq {top}, {bottom}, 99f
    fee 3,50
    ld {x}, -32({top})
    ld {y}, -24({top})
    ld {z}, -16({top})
    ld {w}, -8({top})
    or {x}, {x}, {y}
    or {z}, {z}, {w}
    or {x}, {x}, {z}
    seqz {x}, {x}
    addi {top}, {top}, -32
    store_u64 {x}
    advance

45: // EQ
    need 2
    fee 3,60
    .irp i,-8,-16,-24,-32
    ld {x}, \i({top})
    ld {y}, (\i-32)({top})
    bne {x}, {y}, 46f
    .endr
    li {x}, 1
    j 47f
46:
    li {x}, 0
47:
    addi {top}, {top}, -64
    store_u64 {x}
    advance

48: // LT/GT
    need 2
    fee 3,80
    .irp i,-8,-16,-24,-32
    ld {x}, \i({top})
    ld {y}, (\i-32)({top})
    bne {x}, {y}, 49f
    .endr
    j 46b
49:
    sltu {x}, {x}, {y}
    andi {y}, {op}, 1
    xor {x}, {x}, {y}
    j 47b

50: // AND
    need 2
    fee 3,70
    .irp i,-8,-16,-24,-32
    ld {x}, \i({top})
    ld {y}, (\i-32)({top})
    and {x}, {x}, {y}
    sd {x}, (\i-32)({top})
    .endr
    addi {top}, {top}, -32
    advance

60: // SUB
    need 2
    fee 3,40
    .irp i,-64,-56,-48,-40
    ld {x}, \i({top})
    ld {y}, (\i+32)({top})
    .if \i == -64
    .insn r 0x2b, 2, 2, {z}, {y}, {x}
    .else
    .insn r 0x2b, 2, 3, {z}, {y}, {x}
    .endif
    sd {z}, \i({top})
    .endr
    addi {top}, {top}, -32
    advance

61: // PUSH4
    bgeu {top}, {cap}, 99f
    addi {t}, {ip}, 4
    bgeu {t}, {end}, 99f
    fee 3,60
    lbu {x}, 1({ip})
    .irp i,2,3,4
    lbu {y}, \i({ip})
    slli {x}, {x}, 8
    or {x}, {x}, {y}
    .endr
    store_u64 {x}
    advance 5

.macro heap_word
    // Require high limbs zero and a complete, paid, previously grown word.
    ld {x}, -32({top})
    ld {y}, -24({top})
    ld {z}, -16({top})
    ld {w}, -8({top})
    or {y}, {y}, {z}
    or {y}, {y}, {w}
    bnez {y}, 99f
    bgeu {x}, {covered}, 99f
    add {x}, {heap}, {x}
.endm

62: // MLOAD
    beq {top}, {bottom}, 99f
    heap_word
    fee 3,250
    li {w}, 1
    j 66f

64: // PUSH32
    bgeu {top}, {cap}, 99f
    addi {x}, {ip}, 32
    bgeu {x}, {end}, 99f
    fee 3,290
    addi {x}, {ip}, 1
    addi {top}, {top}, 32
    li {w}, 33
    j 66f

65: // PUSH20
    bgeu {top}, {cap}, 99f
    addi {x}, {ip}, 20
    bgeu {x}, {end}, 99f
    fee 3,220
    lbu {y}, 1({ip})
    .irp j,2,3,4
    lbu {z}, \j({ip})
    slli {y}, {y}, 8
    or {y}, {y}, {z}
    .endr
    sd {y}, 16({top})
    sd zero, 24({top})
    addi {top}, {top}, 32
    li {w}, 21
    // The shared suffix reads offsets 16..31, starting at ip+5.
    addi {x}, {ip}, -11
    j 67f

66:
.macro read_word i
    lbu {y}, \i({x})
    .irp j,1,2,3,4,5,6,7
    lbu {z}, (\i+\j)({x})
    slli {y}, {y}, 8
    or {y}, {y}, {z}
    .endr
    sd {y}, (-8-\i)({top})
.endm
    read_word 0
    read_word 8
67:
    read_word 16
    read_word 24
.purgem read_word
    add {ip}, {ip}, {w}
    j 31b

63: // MSTORE
    need 2
    heap_word
    fee 3,250
    .irp i,0,8,16,24
    ld {y}, (-40-\i)({top})
    sb {y}, (\i+7)({x})
    .irp j,6,5,4,3,2,1,0
    srli {y}, {y}, 8
    sb {y}, (\i+\j)({x})
    .endr
    .endr
    addi {top}, {top}, -64
    advance
.purgem heap_word

98:
    li {op}, 0
99:
    j 100f

.macro duplicate label,n
\label:
    bgeu {top}, {cap}, 99f
    need \n
    fee 3,50
    .irp i,0,8,16,24
    ld {y}, (\i-32*\n)({top})
    sd {y}, \i({top})
    .endr
    addi {top}, {top}, 32
    advance
.endm
.macro exchange label,n
\label:
    need (\n+1)
    fee 3,60
    .irp i,-32,-24,-16,-8
    ld {y}, (\i-32*\n)({top})
    ld {z}, \i({top})
    sd {y}, \i({top})
    sd {z}, (\i-32*\n)({top})
    .endr
    advance
.endm
    duplicate 200,1
    duplicate 201,2
    duplicate 202,3
    duplicate 203,4
    duplicate 204,5
    duplicate 205,6
    duplicate 206,7
    duplicate 207,8
    duplicate 208,9
    duplicate 209,10
    duplicate 210,11
    duplicate 211,12
    duplicate 212,13
    duplicate 213,14
    duplicate 214,15
    duplicate 215,16
    exchange 216,1
    exchange 217,2
    exchange 218,3
    exchange 219,4
    exchange 220,5
    exchange 221,6
    exchange 222,7
    exchange 223,8
    exchange 224,9
    exchange 225,10
    exchange 226,11
    exchange 227,12
    exchange 228,13
    exchange 229,14
    exchange 230,15
    exchange 231,16
.purgem duplicate
.purgem exchange
99:
100:
    li {t}, 4096
    add {gas}, {gas}, {t}
    addi {native}, {native}, 512
.purgem fee
.purgem need
.purgem advance
.purgem store_u64
.purgem landing
.option pop
