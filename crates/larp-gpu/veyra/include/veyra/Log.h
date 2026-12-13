#pragma once
#include <cstdio>
#include <format>
#include <string_view>

namespace veyra::log {
inline void info(const char* topic, std::string_view text) noexcept {
    std::fprintf(stderr, "[%s] %.*s\n", topic, static_cast<int>(text.size()), text.data());
}
inline void warn(const char* topic, std::string_view text) noexcept { info(topic, text); }
inline void error(const char* topic, std::string_view text) noexcept { info(topic, text); }
}
