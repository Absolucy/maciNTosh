// Rust's Windows args_os reads GetCommandLineW directly.
__declspec(dllimport) void ExitProcess(unsigned);
extern int main(int, char **);

// NT4's MSVCRT.dll does not export type_info's vtable; Rust matches panics by
// TypeDescriptor name string and never dispatches virtual methods on it.
const void *const type_info_vtable[1] __asm__("??_7type_info@@6B@") = {0};

void start(void) {
    char *argv[] = {0};
    ExitProcess(main(0, argv));
}
