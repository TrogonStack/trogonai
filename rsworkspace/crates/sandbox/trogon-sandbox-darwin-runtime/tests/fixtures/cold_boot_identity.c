#include <stdio.h>
#include <string.h>
#include <sys/random.h>
#include <sys/sysctl.h>
#include <unistd.h>

enum { ENTROPY_SAMPLE_BYTES = 64 };

static int write_boot_identity(void) {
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

static int write_entropy_sample(void) {
    unsigned char sample[ENTROPY_SAMPLE_BYTES];
    if (getentropy(sample, sizeof(sample)) != 0) {
        fputs("cold entropy sample unavailable\n", stderr);
        return 2;
    }
    if (fwrite(sample, 1, sizeof(sample), stdout) != sizeof(sample)) {
        memset(sample, 0, sizeof(sample));
        return 3;
    }
    memset(sample, 0, sizeof(sample));
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 1) {
        return write_boot_identity();
    }
    if (argc == 2 && strcmp(argv[1], "getentropy") == 0) {
        return write_entropy_sample();
    }
    fputs("usage: cold-boot-identity [getentropy]\n", stderr);
    return 2;
}
