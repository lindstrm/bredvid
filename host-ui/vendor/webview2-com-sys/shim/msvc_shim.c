/*
 * Minimal MSVC-runtime shims so Microsoft's WebView2LoaderStatic.lib (MSVC-compiled COFF)
 * can be linked into a llvm-mingw (x86_64-pc-windows-gnullvm) binary.
 * Needed symbols (from llvm-nm --undefined-only WebView2LoaderStatic.lib) that neither
 * mingw-w64 nor UCRT provide:
 *   - MSVC-mangled operator new/delete variants + std::nothrow
 *   - _Init_thread_header/_footer/_epoch (MSVC "magic statics")
 *   - __security_cookie / __security_check_cookie (/GS)
 */
#include <windows.h>
#include <limits.h>
#include <stdint.h>
#include <stdlib.h>

/* ---- C++ operators with MSVC mangling ---- */
void *msvc_new_nothrow(size_t n, const void *nt) __asm__("??2@YAPEAX_KAEBUnothrow_t@std@@@Z");
void *msvc_new_nothrow(size_t n, const void *nt) { (void)nt; return malloc(n ? n : 1); }

void msvc_delete_sized(void *p, size_t n) __asm__("??3@YAXPEAX_K@Z");
void msvc_delete_sized(void *p, size_t n) { (void)n; free(p); }

void *msvc_new_array(size_t n) __asm__("??_U@YAPEAX_K@Z");
void *msvc_new_array(size_t n) {
    void *p = malloc(n ? n : 1);
    if (!p) abort(); /* throwing new[]: no C++ EH available, abort instead */
    return p;
}

void msvc_delete_array(void *p) __asm__("??_V@YAXPEAX@Z");
void msvc_delete_array(void *p) { free(p); }

/* const std::nothrow_t std::nothrow; (empty struct, 1 byte) */
extern const char msvc_std_nothrow __asm__("?nothrow@std@@3Unothrow_t@1@B");
__attribute__((used)) const char msvc_std_nothrow = 0;

/* ---- MSVC thread-safe local statics (mirrors vcruntime thread_safe_statics.cpp) ---- */
static SRWLOCK g_init_lock = SRWLOCK_INIT;
static CONDITION_VARIABLE g_init_cv = CONDITION_VARIABLE_INIT;
int _Init_global_epoch = INT_MIN;
/* MSVC code reads this via _tls_index + SECREL, so it must be native TLS (.tls$), which
   clang emits for __thread on *-w64-mingw32. */
__thread int _Init_thread_epoch = INT_MIN;

enum { kUninitialized = 0, kBeingInitialized = -1 };

void _Init_thread_header(int *once) {
    AcquireSRWLockExclusive(&g_init_lock);
    if (*once == kUninitialized) {
        *once = kBeingInitialized;
    } else {
        while (*once == kBeingInitialized) {
            SleepConditionVariableSRW(&g_init_cv, &g_init_lock, 100, 0);
            if (*once == kUninitialized) {
                *once = kBeingInitialized;
                ReleaseSRWLockExclusive(&g_init_lock);
                return;
            }
        }
        _Init_thread_epoch = _Init_global_epoch;
    }
    ReleaseSRWLockExclusive(&g_init_lock);
}

void _Init_thread_footer(int *once) {
    AcquireSRWLockExclusive(&g_init_lock);
    ++_Init_global_epoch;
    *once = _Init_global_epoch;
    _Init_thread_epoch = _Init_global_epoch;
    ReleaseSRWLockExclusive(&g_init_lock);
    WakeAllConditionVariable(&g_init_cv);
}

void _Init_thread_abort(int *once) {
    AcquireSRWLockExclusive(&g_init_lock);
    *once = kUninitialized;
    ReleaseSRWLockExclusive(&g_init_lock);
    WakeAllConditionVariable(&g_init_cv);
}

/* ---- /GS stack cookie ---- */
uintptr_t __security_cookie = 0x00002B992DDFA232ull;

/* MSVC callers expect only RCX/flags to be touched (RAX holds the return value), so asm. */
__asm__(
    ".text\n"
    ".globl __security_check_cookie\n"
    ".def __security_check_cookie; .scl 2; .type 32; .endef\n"
    "__security_check_cookie:\n"
    "    cmpq __security_cookie(%rip), %rcx\n"
    "    jne 1f\n"
    "    ret\n"
    "1:  movl $2, %ecx\n" /* FAST_FAIL_STACK_COOKIE_CHECK_FAILURE */
    "    int $0x29\n");

__attribute__((constructor)) static void webview2_shim_init_cookie(void) {
    LARGE_INTEGER pc;
    QueryPerformanceCounter(&pc);
    uintptr_t c = (uintptr_t)pc.QuadPart ^ (uintptr_t)GetTickCount64() ^
                  ((uintptr_t)GetCurrentProcessId() << 32) ^ (uintptr_t)GetCurrentThreadId() ^
                  (uintptr_t)&c;
    c &= 0x0000FFFFFFFFFFFFull;
    if (c == 0 || c == 0x00002B992DDFA232ull) c = 0x00002B992DDFA233ull;
    __security_cookie = c;
}
