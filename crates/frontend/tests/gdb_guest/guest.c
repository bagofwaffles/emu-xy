/* The guest of gdb_real.rs: the same program on both cores. */
volatile unsigned counter, total;

__attribute__((noinline)) int square(int x)
{
    int r = x * x;
    return r;
}

__attribute__((noinline)) int work(int n)
{
    int i, s = 0;
    for (i = 0; i < n; i++)
        s += square(i);
    return s;
}

__attribute__((noreturn)) void start(void)
{
    for (;;) {
        counter = counter + 1;
        total = total + work((counter & 3) + 1);
    }
}
