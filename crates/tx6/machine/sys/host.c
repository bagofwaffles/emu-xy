/* The computer that the machine runs on: Windows, or a Unix.  */
#include "host.h"

static int seconds_turn;

#ifdef _WIN32

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <process.h>
#include <stdlib.h>

uint64_t
host_time (void)
{
  static LARGE_INTEGER rate;    /* counts a second */
  LARGE_INTEGER t;
  if (!rate.QuadPart)
    QueryPerformanceFrequency (&rate);
  QueryPerformanceCounter (&t);
  return (uint64_t)(t.QuadPart / rate.QuadPart) * 1000000000
         + (uint64_t)(t.QuadPart % rate.QuadPart) * 1000000000 / (uint64_t)rate.QuadPart;
}

uint8_t *
host_addresses (size_t size)
{
  return VirtualAlloc (NULL, size, MEM_RESERVE, PAGE_NOACCESS);
}

int
host_memory (uint8_t *p, size_t size)
{
  return VirtualAlloc (p, size, MEM_COMMIT, PAGE_READWRITE) ? 0 : -1;
}

/* fopen would take the path in the code page of the system's language.  */
FILE *
host_open (const char *path, const char *mode)
{
  const int n = MultiByteToWideChar (CP_UTF8, 0, path, -1, NULL, 0);
  wchar_t *wide = n > 0 ? malloc ((size_t)n * sizeof *wide) : NULL, how[8];
  FILE *f = NULL;
  if (wide && MultiByteToWideChar (CP_UTF8, 0, path, -1, wide, n) && MultiByteToWideChar (CP_UTF8, 0, mode, -1, how, 8))
    f = _wfopen (wide, how);
  free (wide);
  return f;
}

int
host_seek (FILE *f, int64_t at, int whence)
{
  return _fseeki64 (f, at, whence);
}

int64_t
host_tell (FILE *f)
{
  return _ftelli64 (f);
}

static SRWLOCK lock = SRWLOCK_INIT;
static CONDITION_VARIABLE turn = CONDITION_VARIABLE_INIT;

static void begin (void) { AcquireSRWLockExclusive (&lock); }
static void end (void) { ReleaseSRWLockExclusive (&lock); }
static void await (void) { SleepConditionVariableSRW (&turn, &lock, INFINITE, 0); }
static void tell (void) { WakeAllConditionVariable (&turn); }

static void second (void (*run) (void));

static unsigned __stdcall
thread (void *run)
{
  second ((void (*) (void))run);
  return 0;
}

int
host_second (void (*run) (void))
{
  const uintptr_t t = _beginthreadex (NULL, 0, thread, (void *)run, 0, NULL);
  if (!t)
    return -1;
  CloseHandle ((HANDLE)t);
  return 0;
}

#else

#include <pthread.h>
#include <sys/mman.h>
#include <time.h>

uint64_t
host_time (void)
{
  struct timespec t;
  clock_gettime (CLOCK_MONOTONIC, &t);
  return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}

uint8_t *
host_addresses (size_t size)
{
  void *p = mmap (NULL, size, PROT_NONE, MAP_PRIVATE | MAP_ANON | MAP_NORESERVE, -1, 0);
  return p == MAP_FAILED ? NULL : p;
}

int
host_memory (uint8_t *p, size_t size)
{
  return mprotect (p, size, PROT_READ | PROT_WRITE) ? -1 : 0;
}

FILE *
host_open (const char *path, const char *mode)
{
  return fopen (path, mode);
}

int
host_seek (FILE *f, int64_t at, int whence)
{
  return fseeko (f, (off_t)at, whence);
}

int64_t
host_tell (FILE *f)
{
  return ftello (f);
}

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t turn = PTHREAD_COND_INITIALIZER;

static void begin (void) { pthread_mutex_lock (&lock); }
static void end (void) { pthread_mutex_unlock (&lock); }
static void await (void) { pthread_cond_wait (&turn, &lock); }
static void tell (void) { pthread_cond_broadcast (&turn); }

static void second (void (*run) (void));

static void *
thread (void *run)
{
  second ((void (*) (void))run);
  return NULL;
}

int
host_second (void (*run) (void))
{
  pthread_t t;
  return pthread_create (&t, NULL, thread, (void *)run) ? -1 : 0;
}

#endif

/* The second thread, from its start on.  */
static void
second (void (*run) (void))
{
  begin ();
  while (!seconds_turn)
    await ();
  end ();
  run ();
}

void
host_turn (int second)
{
  begin ();
  seconds_turn = second;
  tell ();
  while (seconds_turn == second)
    await ();
  end ();
}
