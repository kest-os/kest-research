// Independent KEX1 reader for one x86-64 relocatable. All offsets are
// checked against the fixed layout before following any object data.
#include <elf.h>
#include <stddef.h>

extern long snapshot(void *, unsigned long);

static int equal(const unsigned char *bytes, size_t bound, const char *name)
{
    while (bound && *name && *bytes == *name)
        ++bytes, ++name, --bound;
    return bound && !*name && !*bytes;
}

int inspect(void)
{
    _Alignas(8) unsigned char object[12 * 64];
    unsigned long length = 0;
    for (;;) {
        if (length > 676)
            return 1;
        long n = snapshot(object + length, length);
        if (n < 0 || n > 64)
            return 1;
        if (!n)
            break;
        length += n;
    }
    const Elf64_Ehdr *h = (const void *)object;
    if (length != 676 || !equal(object, EI_NIDENT, "\177ELF\2\1\1") ||
        h->e_version != EV_CURRENT || h->e_type != ET_REL || h->e_machine != EM_X86_64 ||
        h->e_ehsize != sizeof(*h) || h->e_shoff != 228 ||
        h->e_shentsize != sizeof(Elf64_Shdr) || h->e_shnum != 7 ||
        h->e_shstrndx != 6 || h->e_phnum)
        return 2;

    // TinyCC places the section table at a four-byte boundary.
    Elf64_Shdr sections[7];
    for (size_t i = 0; i < sizeof sections; ++i)
        ((unsigned char *)sections)[i] = object[228 + i];
    static const struct {
        unsigned type, offset, size;
        const char *name;
    } expected[] = {
        {SHT_NULL, 0, 0, ""},
        {SHT_PROGBITS, 64, 23, ".text"},
        {SHT_PROGBITS, 88, 0, ".data"},
        {SHT_NOBITS, 88, 0, ".bss"},
        {SHT_SYMTAB, 88, 72, ".symtab"},
        {SHT_STRTAB, 160, 21, ".strtab"},
        {SHT_STRTAB, 181, 44, ".shstrtab"},
    };
    for (int i = 0; i < 7; ++i) {
        Elf64_Shdr s = sections[i];
        if (s.sh_type != expected[i].type || s.sh_offset != expected[i].offset ||
            s.sh_size != expected[i].size || s.sh_name >= 44 ||
            !equal(object + 181 + s.sh_name, 44 - s.sh_name, expected[i].name))
            return 3;
    }
    const Elf64_Sym *symbols = (const void *)(object + 88);
    const Elf64_Sym *tick = &symbols[2];
    if (sections[1].sh_flags != (SHF_ALLOC | SHF_EXECINSTR) ||
        sections[4].sh_link != 5 || sections[4].sh_info != 2 ||
        sections[4].sh_entsize != sizeof(*tick) ||
        symbols[0].st_info || symbols[1].st_info != ELF64_ST_INFO(STB_LOCAL, STT_FILE) ||
        symbols[1].st_shndx != SHN_ABS || symbols[1].st_name != 1 ||
        !equal(object + 161, 20, "<command line>") ||
        tick->st_info != ELF64_ST_INFO(STB_GLOBAL, STT_FUNC) ||
        tick->st_shndx != 1 || tick->st_value || tick->st_size != 23 ||
        tick->st_name != 16 || !equal(object + 176, 5, "tick"))
        return 4;
    return 0;
}
