#include <CommonCrypto/CommonDigest.h>
#include <mach/mach_time.h>
#include <stdio.h>
#include <sys/random.h>
#include <sys/time.h>

// Test-only. Compare digests in the harness without exporting random samples.
int main(void)
{
    unsigned char sample[32], digest[CC_SHA256_DIGEST_LENGTH];
    struct timeval now;
    if (gettimeofday(&now, NULL) != 0 || getentropy(sample, sizeof(sample)) != 0 ||
        CC_SHA256(sample, sizeof(sample), digest) == NULL) {
        return 1;
    }
    printf("clone-probe %lld %llu ", (long long)now.tv_sec, mach_absolute_time());
    for (int i = 0; i < 16; i++) {
        printf("%02x", digest[i]);
    }
    printf("\n");
    return 0;
}
