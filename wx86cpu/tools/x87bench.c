// SPDX-License-Identifier: GPL-2.0-only
// i686-w64-mingw32-gcc -Os -march=i486 -ffreestanding -nostdlib -Wl,-e,_start -mwindows -o x87bench.exe x87bench.c -lkernel32 -luser32
// Run as the shell in a disposable PowerXP guest. Collect [x87] lines on serial.
#include <windows.h>
#include <winternl.h>

static LONG (WINAPI *display)(UNICODE_STRING *);
static unsigned failures;

static void report(const char *name, DWORD ms, DWORD ok) {
	WCHAR line[96];
	unsigned n = wsprintfW(line, L"[x87] %S %lu ms %s\r\n", name, ms, ok ? L"ok" : L"FAIL");
	UNICODE_STRING message = {2 * n, 2 * n + 2, line};
	display(&message);
	failures += !ok;
}

static void check_precision(void) {
	static const double huge = 0x1p60, half = -1.5;
	static const WORD up = 0x0a7f;
	DWORD a, b;
	WORD status;
	// 2^60 + 1 needs the low bits of a real x87 register. Round -1.5
	// upward separately and check that the inexact flag survives the pop.
	__asm__ volatile (
		"fninit\n\t"
		"fldl %3\n\t"
		"fld1\n\t"
		"faddp\n\t"
		"fsubl %3\n\t"
		"fistpl %0\n\t"
		"fldcw %4\n\t"
		"fldl %5\n\t"
		"fistpl %1\n\t"
		"fnstsw %%ax"
		: "=m"(a), "=m"(b), "=a"(status) : "m"(huge), "m"(up), "m"(half) : "st", "st(1)");
	report("precision", 0, a == 1 && b == (DWORD)-1 && (status & 0x387f) == 0x20);

	static const unsigned char raw[10] = {1, 0, 0, 0, 0, 0, 0, 0x80, 0xff, 0x3f};
	unsigned char result[10];
	__asm__ volatile ("fldt %1\n\tfstpt %0" : "=m"(result) : "m"(raw) : "st");
	for (int i = 0; i < 10; ++i)
		if (raw[i] != result[i]) {
			report("m80", 0, FALSE);
			return;
		}
	report("m80", 0, TRUE);
}

static void run(void) {
	static const WORD pc53 = 0x027f;
	static const float half = 0.5f, three = 3.0f, delta = 1.5f;
	static const int integer = -256;
	static const double tenth = 0.1, two = 2.0;
	enum { COUNT = 524288 };
	DWORD n, start, value;
	ULONGLONG wide;
	WORD status;

	__asm__ volatile ("fninit\n\tfldcw %0" :: "m"(pc53));
	n = COUNT;
	value = 0;
	start = GetTickCount();
	__asm__ volatile (
		"1: flds %2\n\t"
		"fcomps %3\n\t"
		"fnstsw %%ax\n\t"
		"sahf\n\t"
		"adcl $0, %1\n\t"
		"decl %0\n\t"
		"jnz 1b"
		: "+&c"(n), "+&r"(value) : "m"(half), "m"(three) : "eax", "cc", "st");
	report("compare", GetTickCount() - start, value == COUNT);

	n = COUNT;
	value = 0;
	start = GetTickCount();
	__asm__ volatile (
		"1: flds %2\n\t"
		"fmuls %3\n\t"
		"fadds %1\n\t"
		"fstps %1\n\t"
		"decl %0\n\t"
		"jnz 1b"
		: "+&c"(n), "+m"(value) : "m"(half), "m"(three) : "cc", "st");
	report("multiply/add", GetTickCount() - start, value == 0x49400000); // 1.5 * COUNT

	n = COUNT;
	start = GetTickCount();
	__asm__ volatile (
		"1: fildl %2\n\t"
		"fadds %3\n\t"
		"fistpl %1\n\t"
		"decl %0\n\t"
		"jnz 1b"
		: "+&c"(n), "=m"(value) : "m"(integer), "m"(delta) : "cc", "st");
	report("integer", GetTickCount() - start, value == (DWORD)-254);

	n = COUNT;
	start = GetTickCount();
	__asm__ volatile (
		"fldz\n\t"
		"1: fld1\n\t"
		"faddp\n\t"
		"decl %0\n\t"
		"jnz 1b\n\t"
		"fistpl %1"
		: "+&c"(n), "=m"(value) :: "cc", "st", "st(1)");
	report("push/add/pop", GetTickCount() - start, value == COUNT);

	n = COUNT;
	start = GetTickCount();
	__asm__ volatile (
		"fnclex\n\t"
		"fldl %3\n\t"
		"fldz\n\t"
		"1: fadd %%st(1), %%st\n\t"
		"decl %0\n\t"
		"jnz 1b\n\t"
		"fstpl %1\n\t"
		"fstp %%st(0)\n\t"
		"fnstsw %%ax"
		: "+&c"(n), "=m"(wide), "=a"(status) : "m"(tenth) : "cc", "st", "st(1)");
	// Start at zero and round each of COUNT additions to nearest binary64.
	report("inexact", GetTickCount() - start, wide == 0x40e9999999989697ULL && (status & 0x387f) == 0x20);

	n = COUNT;
	start = GetTickCount();
	__asm__ volatile (
		"fnclex\n\t"
		"1: fldl %3\n\t"
		"fsqrt\n\t"
		"fstpl %1\n\t"
		"decl %0\n\t"
		"jnz 1b\n\t"
		"fnstsw %%ax"
		: "+&c"(n), "=m"(wide), "=a"(status) : "m"(two) : "cc", "st");
	report("sqrt", GetTickCount() - start, wide == 0x3ff6a09e667f3bcdULL && (status & 0x387f) == 0x20);
}

void start(void) {
	display = (void *)GetProcAddress(GetModuleHandleA("ntdll.dll"), "NtDisplayString");
	if (!display)
		ExitProcess(2);
	check_precision();
	for (int i = 0; i < 3; i++)
		run();
	report("done", 0, failures == 0);
	Sleep(10000);
	ExitProcess(failures != 0);
}
