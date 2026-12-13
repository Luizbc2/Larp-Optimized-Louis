// GPL-3.0. Only the bundled XeSS-FG module in this process, before the first context.
#include "veyra/gfx/XessMfgUnlock.h"
#include "veyra/gfx/XessPacing.h"
#include "veyra/Log.h"

using namespace veyra::gfx;

extern "C" int louis_xess_three(HMODULE provider) noexcept {
    try {
        if (!provider || provider != GetModuleHandleW(L"libxess_fg.dll")) return 0;
        auto result = XessMfgUnlock::apply(provider, 2);
        if (!result.applied) return 0;
        if (XessPacing::install(provider, 2).installed) return 1;
        XessMfgUnlock::release();
    } catch (...) {
        // An unexpected exception during setup must not leave a partial provider in use.
        return -1;
    }
    return 0;
}
