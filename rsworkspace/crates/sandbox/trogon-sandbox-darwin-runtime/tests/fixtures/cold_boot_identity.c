#include <stdio.h>
#include <sys/sysctl.h>
#include <unistd.h>

int main(void) {
    char identity[128] = {0};
    size_t length = sizeof(identity);
    if (sysctlbyname("kern.bootsessionuuid", identity, &length, NULL, 0) != 0 || length < 2 || length > sizeof(identity)) {
        fputs("cold boot identity unavailable\n", stderr);
        return 2;
    }
    if (identity[length - 1] == '\0') {
        --length;
    }
    if (fwrite(identity, 1, length, stdout) != length) {
        return 3;
    }
    return 0;
}
