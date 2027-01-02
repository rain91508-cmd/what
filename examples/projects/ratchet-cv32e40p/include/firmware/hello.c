/* SPDX-License-Identifier: MIT
 * WHAT CV32E40P demo firmware. The ELF is intentionally built with DWARF.
 */
#define UARTDR (*(volatile unsigned int *)0x10000000u)
#define DONEREG (*(volatile unsigned int *)0x20000000u)
static void putc_(char c) { UARTDR = (unsigned int)c; }
static unsigned int fib(unsigned int n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
int main(void) {
  const char *s = "Hello from CV32E40P! fib(10) = ";
  while (*s) putc_(*s++);
  unsigned int value = fib(10);
  char buf[12]; int n = 0;
  if (!value) putc_('0');
  while (value) { buf[n++] = (char)('0' + value % 10); value /= 10; }
  while (n) putc_(buf[--n]);
  putc_('\n');
  DONEREG = 1;
  for (;;) { }
}
