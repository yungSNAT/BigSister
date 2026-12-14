/* vfork + wait4 supervisor: sup <uid> <gid> <stdout-file> <prog> [args...] -> "ns<TAB>maxrss_kib<TAB>status"
 * Build it static (gcc -O2 -static): until execve the vforked child shares this process's
 * memory, which its ru_maxrss also counts, so the supervisor must stay tiny. */
#define _GNU_SOURCE
#include <fcntl.h>
#include <grp.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
extern char **environ;
int main(int argc, char **argv) {
    if (argc < 5) return 2;
    uid_t uid = (uid_t)atoi(argv[1]);
    gid_t gid = (gid_t)atoi(argv[2]);
    int out = open(argv[3], O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (out < 0) return 2;
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    pid_t pid = vfork();
    if (pid < 0) return 2;
    if (pid == 0) {
        dup2(out, 1);
        if (setgroups(0, NULL) || setgid(gid) || setuid(uid)) _exit(126);
        execve(argv[4], argv + 4, environ);
        _exit(127);
    }
    int st;
    struct rusage ru;
    if (wait4(pid, &st, 0, &ru) != pid) return 2;
    clock_gettime(CLOCK_MONOTONIC, &b);
    long long ns = (b.tv_sec - a.tv_sec) * 1000000000LL + (b.tv_nsec - a.tv_nsec);
    printf("%lld\t%ld\t%d\n", ns, ru.ru_maxrss, st);
    return 0;
}
