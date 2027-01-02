#include "elf_art_resolver.h"

#include <elf.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#include <cstdio>
#include <cstring>
#include <fstream>
#include <sstream>

namespace oplus_decimal {

bool ElfArtResolver::Init() {
    if (!FindMappedLibArt()) {
        return false;
    }
    return ParseElfFile(libart_path_);
}

bool ElfArtResolver::FindMappedLibArt() {
    std::ifstream maps("/proc/self/maps");
    if (!maps.is_open()) {
        return false;
    }
    std::string line;
    while (std::getline(maps, line)) {
        // Match /apex/com.android.art/lib64/libart.so or /system/lib64/libart.so
        if (line.find("/libart.so") == std::string::npos) {
            continue;
        }
        // Only consider the first mapping (offset == 0) as ELF base
        uintptr_t start = 0;
        uintptr_t end = 0;
        uintptr_t offset = 0;
        char perms[8] = {0};
        unsigned int dev_maj = 0, dev_min = 0;
        unsigned long inode = 0;
        char path[512] = {0};
        int n = std::sscanf(line.c_str(), "%lx-%lx %7s %lx %x:%x %lu %511s",
                            &start, &end, perms, &offset, &dev_maj, &dev_min, &inode, path);
        if (n == 8 && offset == 0) {
            // Confirm exact filename suffix "/libart.so"
            std::string p(path);
            if (p.size() >= 10 && p.compare(p.size() - 10, 10, "/libart.so") == 0) {
                base_addr_ = start;
                libart_path_ = p;
                return true;
            }
        }
    }
    return false;
}

bool ElfArtResolver::ParseElfFile(const std::string& path) {
    int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        return false;
    }
    struct stat st {};
    if (fstat(fd, &st) != 0 || st.st_size < static_cast<off_t>(sizeof(Elf64_Ehdr))) {
        close(fd);
        return false;
    }
    size_t file_size = static_cast<size_t>(st.st_size);
    void* mapped = mmap(nullptr, file_size, PROT_READ, MAP_PRIVATE, fd, 0);
    close(fd);
    if (mapped == MAP_FAILED) {
        return false;
    }

    const auto* base = static_cast<const uint8_t*>(mapped);
    const auto* ehdr = reinterpret_cast<const Elf64_Ehdr*>(base);

    bool ok = false;
    if (std::memcmp(ehdr->e_ident, ELFMAG, SELFMAG) == 0 &&
        ehdr->e_ident[EI_CLASS] == ELFCLASS64 &&
        ehdr->e_phoff + static_cast<size_t>(ehdr->e_phnum) * ehdr->e_phentsize <= file_size &&
        ehdr->e_shoff + static_cast<size_t>(ehdr->e_shnum) * ehdr->e_shentsize <= file_size) {
        // Compute load_bias = base_addr - min PT_LOAD p_vaddr
        uintptr_t min_vaddr = UINTPTR_MAX;
        const auto* phdrs = reinterpret_cast<const Elf64_Phdr*>(base + ehdr->e_phoff);
        for (uint16_t i = 0; i < ehdr->e_phnum; ++i) {
            if (phdrs[i].p_type == PT_LOAD && phdrs[i].p_vaddr < min_vaddr) {
                min_vaddr = phdrs[i].p_vaddr;
            }
        }
        if (min_vaddr == UINTPTR_MAX) {
            min_vaddr = 0;
        }
        load_bias_ = base_addr_ - min_vaddr;

        // Parse both SHT_DYNSYM and SHT_SYMTAB
        const auto* shdrs = reinterpret_cast<const Elf64_Shdr*>(base + ehdr->e_shoff);
        for (uint16_t i = 0; i < ehdr->e_shnum; ++i) {
            if (shdrs[i].sh_type != SHT_DYNSYM && shdrs[i].sh_type != SHT_SYMTAB) {
                continue;
            }
            if (shdrs[i].sh_link >= ehdr->e_shnum || shdrs[i].sh_entsize == 0) {
                continue;
            }
            const auto& sym_sec = shdrs[i];
            const auto& str_sec = shdrs[sym_sec.sh_link];
            if (sym_sec.sh_offset + sym_sec.sh_size > file_size ||
                str_sec.sh_offset + str_sec.sh_size > file_size) {
                continue;
            }
            const auto* syms = reinterpret_cast<const Elf64_Sym*>(base + sym_sec.sh_offset);
            const char* strtab = reinterpret_cast<const char*>(base + str_sec.sh_offset);
            size_t count = sym_sec.sh_size / sym_sec.sh_entsize;
            for (size_t j = 0; j < count; ++j) {
                if (syms[j].st_value == 0 || syms[j].st_name >= str_sec.sh_size) {
                    continue;
                }
                const char* name = strtab + syms[j].st_name;
                if (name[0] != '\0') {
                    symbols_.emplace(name, load_bias_ + syms[j].st_value);
                }
            }
        }
        ok = !symbols_.empty();
    }

    munmap(mapped, file_size);
    return ok;
}

void* ElfArtResolver::Resolve(std::string_view symbol_name) const {
    auto it = symbols_.find(std::string(symbol_name));
    if (it != symbols_.end()) {
        return reinterpret_cast<void*>(it->second);
    }
    return nullptr;
}

void* ElfArtResolver::ResolvePrefix(std::string_view prefix) const {
    for (const auto& [name, addr] : symbols_) {
        if (name.size() >= prefix.size() &&
            name.compare(0, prefix.size(), prefix.data(), prefix.size()) == 0) {
            return reinterpret_cast<void*>(addr);
        }
    }
    return nullptr;
}

}  // namespace oplus_decimal
