#include <kern/thread_call.h>
#include <sys/random.h>

// Included by bsd_init.c on the single-CPU ARM64 virtual board.
static thread_call_t trogon_clone_call;

static void
trogon_clone_poll(thread_call_param_t arg0, thread_call_param_t arg1)
{
    (void)arg0;
    (void)arg1;
    register uint64_t epoch_us __asm__("x0");
    __asm__ volatile("mrs %0, S3_0_C15_C10_0" : "=r"(epoch_us) :: "memory");
    if (epoch_us != 0) {
        uint64_t seed[4];
        for (int i = 0; i < 4; ++i) {
            __asm__ volatile("mrs %0, S3_0_C15_C10_1" : "=r"(seed[i]) :: "memory");
        }
        int error = write_random(seed, sizeof(seed));
        for (int i = 0; i < 4; ++i) {
            ((volatile uint64_t *)seed)[i] = 0;
        }
        if (error != 0) {
            panic("clone reseed failed");
        }
        clock_set_calendar_microtime(epoch_us / 1000000, epoch_us % 1000000);
        __asm__ volatile("msr S3_0_C15_C10_2, %0" :: "r"((uint64_t)1) : "memory");
    }
    uint64_t deadline;
    clock_interval_to_deadline(10, NSEC_PER_MSEC, &deadline);
    thread_call_enter_delayed(trogon_clone_call, deadline);
}

static void
trogon_clone_init(void)
{
    if (PE_parse_boot_argn("-trgclone", NULL, 0)) {
        trogon_clone_call = thread_call_allocate(trogon_clone_poll, NULL);
        if (trogon_clone_call == NULL) {
            panic("clone thread call unavailable");
        }
        thread_call_enter(trogon_clone_call);
    }
}
