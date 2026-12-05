// glibc allocator-in-use proxy: uordblks + hblkhd, not RSS or a live-object count.
#define _GNU_SOURCE
#include <fcntl.h>
#include <malloc.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

static int fd;
static void *sample(void *arg) {
    (void)arg;
    const struct timespec delay = {0, 10000000};
    for (;;) {
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        struct mallinfo2 info = mallinfo2();
        char line[160];
        int n = snprintf(line, sizeof(line), "%lld,%zu,%zu,%zu\n",
            (long long)now.tv_sec * 1000000000LL + now.tv_nsec,
            info.uordblks, info.hblkhd, info.arena);
        if (write(fd, line, n) != n) _exit(125);
        nanosleep(&delay, NULL);
    }
    return NULL;
}
__attribute__((constructor)) static void start(void) {
    const char *path = getenv("HARNX_BASELINE_HEAP_CSV");
    if (!path) return;
    fd = open(path, O_WRONLY|O_CREAT|O_APPEND|O_CLOEXEC, 0600);
    if (fd < 0) _exit(124);
    // Only the HTTP server is measured. Child processes don't inherit the sampler.
    unsetenv("LD_PRELOAD");
    unsetenv("HARNX_BASELINE_HEAP_CSV");
    pthread_t thread;
    if (pthread_create(&thread, NULL, sample, NULL)) _exit(123);
    pthread_detach(thread);
}
