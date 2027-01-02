#pragma once

#include <cstdint>
#include <string>
#include <string_view>
#include <unordered_map>

namespace oplus_decimal {

// Resolves exported and internal ELF64 symbols from the mapped libart.so
// (including /apex/com.android.art/lib64/libart.so across APEX namespaces).
class ElfArtResolver {
public:
    bool Init();
    void* Resolve(std::string_view symbol_name) const;
    void* ResolvePrefix(std::string_view prefix) const;
    const std::string& libart_path() const { return libart_path_; }
    uintptr_t load_bias() const { return load_bias_; }

private:
    bool FindMappedLibArt();
    bool ParseElfFile(const std::string& path);

    std::string libart_path_;
    uintptr_t base_addr_ = 0;
    uintptr_t load_bias_ = 0;
    std::unordered_map<std::string, uintptr_t> symbols_;
};

}  // namespace oplus_decimal
