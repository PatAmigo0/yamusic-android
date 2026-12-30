"""Доделать библиотеку после BOLT.

  finish.py ВХОД ВЫХОД   заплатки от ошибки 843419 и сжатая таблица перемещений
  finish.py --check ФАЙЛ сколько в файле опасных последовательностей

Cortex-A53 с ошибкой 843419 изредка читает не тот адрес, если ADRP стоит в последних двух словах
страницы, а за ним идут обращения к памяти. lld такие места обходит, BOLT его заплатки снимает и
расставляет код заново. Правила поиска те же, что в AArch64ErrataFix.cpp у lld.
"""
import struct
import sys

PAGE = 0x1000
EXEC, PROGBITS, LOAD, DYNAMIC = 4, 1, 1, 2
DT_RELA, DT_RELASZ, DT_ANDROID_RELA, DT_ANDROID_RELASZ = 7, 8, 0x60000011, 0x60000012
SHT_RELA, SHT_ANDROID_RELA = 4, 0x60000002
R_RELATIVE = 0x403
BY_INFO, BY_DELTA, HAS_ADDEND = 1, 2, 8


class Elf:
    def __init__(self, path):
        with open(path, "rb") as f:
            self.b = bytearray(f.read())
        phoff, self.shoff = struct.unpack_from("<QQ", self.b, 0x20)
        phnum, _, self.shnum, names = struct.unpack_from("<HHHH", self.b, 0x38)
        self.segments = [struct.unpack_from("<IIQQQQQQ", self.b, phoff + 56 * i) for i in range(phnum)]
        heads = [struct.unpack_from("<IIQQQQIIQQ", self.b, self.shoff + 64 * i) for i in range(self.shnum)]
        self.sections = [(self.text(heads[names][4] + h[0]), *h[1:6]) for h in heads]

    def text(self, at):
        return self.b[at:self.b.index(0, at)].decode()

    def word(self, at):
        return struct.unpack_from("<I", self.b, at)[0]

    def code(self):
        """Куски кода: адрес, место в файле, размер."""
        return [(addr, off, size) for _, kind, flags, addr, off, size in self.sections if kind == PROGBITS and flags & EXEC]

    def offset(self, addr):
        return next(s[2] + addr - s[3] for s in self.segments if s[0] == LOAD and s[3] <= addr < s[3] + s[5])


def is_memory(i):
    return i & 0x0A000000 == 0x08000000


def is_literal(i):
    return i & 0x3B000000 == 0x18000000


def is_branch(i):
    return i & 0xFE000000 in (0x54000000, 0xD6000000) or i & 0x7C000000 in (0x14000000, 0x34000000)


def writes_base(i, reg):
    moves = i & 0x3B200C00 in (0x38000400, 0x38000C00) or i & 0x3A800000 == 0x28800000 or i & 0xBE800000 == 0x0C800000
    return moves and (i >> 5) & 31 == reg


def loads_into(i, reg):
    vector = i & 0x04000000
    single = i & 0x3B000000 in (0x39000000, 0x38000000) and not vector and (i >> 22) & 3 or i & 0x3F400000 == 0x08400000
    pair = i & 0x3A400000 == 0x28400000 and not vector
    return bool(single) and i & 31 == reg or pair and reg in (i & 31, (i >> 10) & 31)


def is_by_page(i, reg):
    return i & 0x3B000000 == 0x39000000 and (i >> 5) & 31 == reg


def dangerous(elf):
    """Адреса последних команд опасных последовательностей: их и уносят в заплатку."""
    found = []
    for addr, off, size in elf.code():
        for page in range(addr & -PAGE, addr + size, PAGE):
            for at in (page + PAGE - 8, page + PAGE - 4):
                if at < addr or at + 16 > addr + size:
                    continue
                first, second, third, fourth = struct.unpack_from("<4I", elf.b, off + at - addr)
                reg = first & 31
                if first & 0x9F000000 != 0x90000000 or not is_memory(second) or is_literal(second):
                    continue
                if writes_base(second, reg) or loads_into(second, reg):
                    continue
                if is_by_page(third, reg):
                    found.append(at + 8)
                elif not is_branch(third) and is_by_page(fourth, reg):
                    found.append(at + 12)
    return found


def patch(elf):
    """Команду уносим в пустое место перед горячим кодом, на её месте переход туда, а оттуда обратно."""
    places = dangerous(elf)
    if not places:
        return 0
    hot = next(s for s in elf.sections if s[0] == ".text")
    addr, room = hot[3], hot[4]
    for place in places:
        addr, room = addr - 8, room - 8
        if elf.b[room - 8:room + 8] != bytes(16):
            sys.exit("нет места под заплатку 843419")
        at = elf.offset(place)
        jump = lambda source, target: 0x14000000 | ((target - source) >> 2) & 0x3FFFFFF
        struct.pack_into("<II", elf.b, room, elf.word(at), jump(addr + 4, place + 4))
        struct.pack_into("<I", elf.b, at, jump(place, addr))
    return len(places)


def sleb(value):
    out = bytearray()
    while True:
        low, value = value & 0x7F, value >> 7
        if value == 0 and not low & 0x40 or value == -1 and low & 0x40:
            return bytes(out + bytes([low]))
        out.append(low | 0x80)


def aps2(entries):
    """Таблица перемещений в виде APS2, как `--pack-dyn-relocs=android` у lld."""
    relative = sorted(e for e in entries if e[1] == R_RELATIVE)
    other = sorted((e for e in entries if e[1] not in (R_RELATIVE, 0)), key=lambda e: (e[1], e[0]))
    out = [b"APS2", sleb(len(relative) + len(other)), sleb(0)]
    last = {"at": 0, "addend": 0}

    def group(items, flags, delta=0):
        out.extend((sleb(len(items)), sleb(flags)))
        if flags & BY_DELTA:
            out.append(sleb(delta))
        if flags & BY_INFO:
            out.append(sleb(items[0][1]))
        for at, info, addend in items:
            if not flags & BY_DELTA:
                out.append(sleb(at - last["at"]))
            if not flags & BY_INFO:
                out.append(sleb(info))
            out.append(sleb(addend - last["addend"]))
            last.update(at=at, addend=addend)

    # Соседям через восемь байт свой сдвиг не нужен.
    loose, i = [], 0
    while i < len(relative):
        end = i + 1
        while end < len(relative) and relative[end][0] - relative[end - 1][0] == 8:
            end += 1
        if end - i < 8:
            loose += relative[i:end]
        else:
            group(loose + [relative[i]], BY_INFO | HAS_ADDEND)
            group(relative[i + 1:end], BY_INFO | BY_DELTA | HAS_ADDEND, 8)
            loose = []
        i = end
    for items, flags in ((loose, BY_INFO | HAS_ADDEND), (other, HAS_ADDEND)):
        if items:
            group(items, flags)
    return b"".join(out)


def pack(elf):
    """Таблица ложится на прежнее место. Хвост за ней остаётся нулями: его никто не читает."""
    dynamic = next(s for s in elf.segments if s[0] == DYNAMIC)
    tags = {struct.unpack_from("<q", elf.b, at)[0]: at for at in range(dynamic[2], dynamic[2] + dynamic[5], 16)}
    addr, size = (struct.unpack_from("<Q", elf.b, tags[t] + 8)[0] for t in (DT_RELA, DT_RELASZ))
    at = elf.offset(addr)
    packed = aps2([struct.unpack_from("<QQq", elf.b, at + i) for i in range(0, size, 24)])
    elf.b[at:at + size] = packed.ljust(size, b"\0")
    struct.pack_into("<q", elf.b, tags[DT_RELA], DT_ANDROID_RELA)
    struct.pack_into("<qQ", elf.b, tags[DT_RELASZ], DT_ANDROID_RELASZ, len(packed))
    for i, section in enumerate(elf.sections):
        if section[1] == SHT_RELA and section[3] == addr:
            head = elf.shoff + 64 * i
            struct.pack_into("<I", elf.b, head + 4, SHT_ANDROID_RELA)
            struct.pack_into("<Q", elf.b, head + 32, len(packed))
            struct.pack_into("<Q", elf.b, head + 56, 1)
    return size, len(packed)


def main():
    if sys.argv[1] == "--check":
        found = dangerous(Elf(sys.argv[2]))
        print(f"843419: опасных мест {len(found)}", *map(hex, found[:8]))
        sys.exit(bool(found))
    elf = Elf(sys.argv[1])
    patched = patch(elf)
    if dangerous(elf):
        sys.exit("заплатки 843419 легли не все")
    before, after = pack(elf)
    with open(sys.argv[2], "wb") as f:
        f.write(elf.b)
    print(f"заплаток 843419: {patched}, таблица перемещений: {before} -> {after} байт")


if __name__ == "__main__":
    main()
