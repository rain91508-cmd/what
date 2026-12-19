/* hello.c — firmware for the WHAT picorv32-hello demo.
 *
 * Built with the shell's tcc32 (RISC-V 32) and converted to a
 * memory image by elf2hex; runs on the PicoRV32 core in soc_tb.v.
 * The core's STACKADDR parameter points the stack at the top of
 * RAM, so plain C works from _start with no assembly startup.
 *
 * The rv32 TCC backend is integer-only (no float, no long long),
 * which is all this program needs: characters go out through the
 * memory-mapped UART at 0x10000000, and a write to 0x20000000
 * tells the testbench the program is done.
 */
#define UARTDR  (*(volatile unsigned int *)0x10000000)
#define DONEREG (*(volatile unsigned int *)0x20000000)

static void putc_(char c)
{
	UARTDR = (unsigned int)c;
}

static void puts_(const char *s)
{
	while (*s)
		putc_(*s++);
}

static void print_uint(unsigned int v)
{
	char buf[11];
	int n = 0;
	if (v == 0) {
		putc_('0');
		return;
	}
	while (v) {
		buf[n++] = (char)('0' + (v % 10));
		v /= 10;
	}
	while (n)
		putc_(buf[--n]);
}

static unsigned int fib(unsigned int n)
{
	return n < 2 ? n : fib(n - 1) + fib(n - 2);
}

void _start(void)
{
	puts_("Hello from PicoRV32! fib(12) = ");
	print_uint(fib(12));
	putc_('\n');
	DONEREG = 1;
	for (;;) {
	}
}
