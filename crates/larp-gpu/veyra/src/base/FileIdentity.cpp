#include "veyra/FileIdentity.h"

#include <windows.h>
#include <bcrypt.h>
#include <array>
#include <format>
#include <vector>

#include "veyra/Log.h"

#pragma comment(lib, "bcrypt.lib")
namespace veyra {

namespace {

constexpr size_t kHashChunkBytes = 1u << 20; // 1 MiB read chunks

std::string bytesToHexUpper(const std::array<unsigned char, 32>& bytes)
{
    static const char* kHex = "0123456789ABCDEF";
    std::string hex;
    hex.reserve(bytes.size() * 2);
    for (const unsigned char byte : bytes) {
        hex.push_back(kHex[byte >> 4]);
        hex.push_back(kHex[byte & 0x0F]);
    }
    return hex;
}

bool computeSha256(const std::wstring& path, std::string& hexOut, uint64_t& sizeOut)
{
    BCRYPT_ALG_HANDLE algorithm = nullptr;
    NTSTATUS status = BCryptOpenAlgorithmProvider(&algorithm, BCRYPT_SHA256_ALGORITHM, nullptr, 0);
    if (!BCRYPT_SUCCESS(status)) {
        log::error("base", std::format("sha256: BCryptOpenAlgorithmProvider failed ntstatus=0x{:X}", static_cast<uint32_t>(status)));
        return false;
    }

    BCRYPT_HASH_HANDLE hash = nullptr;
    status = BCryptCreateHash(algorithm, &hash, nullptr, 0, nullptr, 0, 0);
    if (!BCRYPT_SUCCESS(status)) {
        BCryptCloseAlgorithmProvider(algorithm, 0);
        log::error("base", std::format("sha256: BCryptCreateHash failed ntstatus=0x{:X}", static_cast<uint32_t>(status)));
        return false;
    }

    HANDLE file = CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (file == INVALID_HANDLE_VALUE) {
        const DWORD lastError = GetLastError();
        BCryptDestroyHash(hash);
        BCryptCloseAlgorithmProvider(algorithm, 0);
        log::error("base", std::format("sha256: CreateFileW failed lastError={} path-suffix-check", lastError));
        return false;
    }

    LARGE_INTEGER size{};
    if (!GetFileSizeEx(file, &size)) {
        const DWORD lastError = GetLastError();
        CloseHandle(file);
        BCryptDestroyHash(hash);
        BCryptCloseAlgorithmProvider(algorithm, 0);
        log::error("base", std::format("sha256: GetFileSizeEx failed lastError={}", lastError));
        return false;
    }
    sizeOut = static_cast<uint64_t>(size.QuadPart);

    std::vector<unsigned char> buffer(kHashChunkBytes);
    for (;;) {
        DWORD readBytes = 0;
        if (!ReadFile(file, buffer.data(), static_cast<DWORD>(buffer.size()), &readBytes, nullptr)) {
            const DWORD lastError = GetLastError();
            CloseHandle(file);
            BCryptDestroyHash(hash);
            BCryptCloseAlgorithmProvider(algorithm, 0);
            log::error("base", std::format("sha256: ReadFile failed lastError={}", lastError));
            return false;
        }
        if (readBytes == 0) {
            break;
        }
        status = BCryptHashData(hash, buffer.data(), readBytes, 0);
        if (!BCRYPT_SUCCESS(status)) {
            CloseHandle(file);
            BCryptDestroyHash(hash);
            BCryptCloseAlgorithmProvider(algorithm, 0);
            log::error("base", std::format("sha256: BCryptHashData failed ntstatus=0x{:X}", static_cast<uint32_t>(status)));
            return false;
        }
    }
    CloseHandle(file);

    std::array<unsigned char, 32> digest{};
    status = BCryptFinishHash(hash, digest.data(), static_cast<ULONG>(digest.size()), 0);
    BCryptDestroyHash(hash);
    BCryptCloseAlgorithmProvider(algorithm, 0);
    if (!BCRYPT_SUCCESS(status)) {
        log::error("base", std::format("sha256: BCryptFinishHash failed ntstatus=0x{:X}", static_cast<uint32_t>(status)));
        return false;
    }

    hexOut = bytesToHexUpper(digest);
    return true;
}

} // namespace
bool computeFileSha256(const std::wstring& path, std::string& hex, uint64_t& size)
{
    return computeSha256(path, hex, size);
}

} // namespace veyra
