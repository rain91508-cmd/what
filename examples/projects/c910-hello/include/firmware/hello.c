// c910-hello firmware: RAM at 0x0 (rvba = 0), UART byte store at
// 0x60000000, done register at 0x60000008 (harness MMIO).
// RAM must be below 16 MiB: SYSMAP region 0 (PA < 16 MiB) is the
// cacheable region; 0x80000000 is device-flagged and instruction
// fetch there faults. See README.md.
#define UART ((volatile unsigned char *)0x60000000UL)
#define DONE ((volatile unsigned long *)0x60000008UL)

static void putc_(char c) {
  // No inter-character delay: byte stores to the UART MMIO are
  // not coalesced on this path (verified), and a volatile delay
  // loop's stack traffic costs ~600 cycles per character here.
  *UART = (unsigned char)c;
}
static void puts_(const char *s) {
  while (*s) putc_(*s++);
}
// Iterative on purpose: recursive fib(12) is ~62k cycles on this
// model (stack traffic over the AXI RAM), iterative is ~2.9k
// cycles total including the ~2.1k-cycle cache/L2 invalidate.
static long fib(long n) {
  long a = 0, b = 1;
  while (n-- > 0) {
    long t = a + b;
    a = b;
    b = t;
  }
  return a;
}

int main(void) {
  puts_("Hello from C910! fib(12) = ");
  long v = fib(12);
  char buf[24];
  int i = 0;
  if (v == 0) buf[i++] = '0';
  char rev[24];
  int j = 0;
  while (v > 0) {
    rev[j++] = (char)('0' + v % 10);
    v /= 10;
  }
  while (j > 0) buf[i++] = rev[--j];
  buf[i++] = '\n';
  buf[i] = 0;
  puts_(buf);
  *DONE = 1;
  return 0;
}
