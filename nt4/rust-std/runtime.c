// Rust's Windows args_os reads GetCommandLineW directly.
__declspec(dllimport) void ExitProcess(unsigned);
extern int main(int, char **);

void start(void) {
    char *argv[] = {0};
    ExitProcess(main(0, argv));
}
