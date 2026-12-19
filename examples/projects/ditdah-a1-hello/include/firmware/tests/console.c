/* SPDX-FileCopyrightText: 2026 Huang Rui <vowstar@gmail.com> */
/* SPDX-License-Identifier: MIT */
/* Console test, C version of the original tests/console.S: each
   hart prints "hart <id> online" through the runtime console
   primitives. The message print is a critical section (see
   __console_lock below), so the two harts' lines never
   interleave on the shared console device. */

typedef unsigned int u32;
typedef unsigned long u64;

/* Runtime console primitives (runtime/console.S): console_putc
   stores one character (in a0) to this hart's console slot;
   console_put_words walks a zero-terminated word array of
   character codes, one console_putc per word. */
void console_putc(u32 c);
void console_put_words(const u32 *words);

/* BSS probe: defined here, in .bss. _start (hart 0 only) zeroes
   .bss before raising __boot_ready, so a nonzero value at main
   means the BSS clear did not happen; the test then fails
   instead of printing. */
u64 __console_bss_probe;

/* The console lock lives in .data, not .bss: it is initialized
   to 0 by the loaded image itself and _start never clears .data
   (it zeroes only the .bss range, and only hart 0 does that,
   before raising __boot_ready). No hart can therefore observe
   the lock as anything but 0 at boot, and nothing re-clears it
   afterwards. The section attribute pins the placement: a plain
   zero-initialized definition would be allocated to .bss. */
__attribute__((section(".data")))
static volatile u32 __console_lock = 0;

static u32 read_mhartid(void)
{
    u32 id;
    __asm__ volatile("csrr %0, mhartid" : "=r"(id));
    return id;
}

int main(void)
{
    static const u32 prefix[] = { 104, 97, 114, 116, 32, 0 };
    static const u32 suffix[] = { 32, 111, 110, 108, 105, 110, 101, 10, 0 };
    u32 id;

    if (__console_bss_probe != 0)
        return 1;

    /* Console critical section: both harts print through the
       same console device and their character stores would
       otherwise interleave one character at a time. Hold the
       lock across the whole message -- prefix, hart digit and
       the newline-terminated suffix -- so each line is atomic.
       The __atomic exchanges lower to amoswap.w with .aq / .rl
       ordering (the configuration implements the A extension
       and RAM is an atomic region), matching the original
       assembly test's spinlock. */
    while (__atomic_exchange_n(&__console_lock, 1u, __ATOMIC_ACQUIRE) != 0)
        ;
    console_put_words(prefix);
    id = read_mhartid();
    console_putc(id < 10 ? (u32)'0' + id : (u32)'a' + (id - 10));
    console_put_words(suffix);
    (void)__atomic_exchange_n(&__console_lock, 0u, __ATOMIC_RELEASE);
    return 0;
}
