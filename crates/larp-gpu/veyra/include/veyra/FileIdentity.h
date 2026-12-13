#pragma once
#include <cstdint>
#include <string>
namespace veyra {
bool computeFileSha256(const std::wstring& path, std::string& hex, uint64_t& size);
}
