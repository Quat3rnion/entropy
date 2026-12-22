#define _POSIX_C_SOURCE 200809L
#include "shim.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

enum { MAX_BYTES = 3 * 2304 * 4, GUARD = 128 };
static device *d;
static kernel *k[2];
static uint8_t *packed[2];
static void *x, *gamma, *output;

static void fail(const char *msg) {
    fprintf(stderr, "rms harness: %s\n", msg);
    exit(EXIT_FAILURE);
}

static void check(result r) {
    if (r.operation) {
        fprintf(stderr, "rms harness: %s (HSA status %#x)\n", r.operation, r.status);
        exit(EXIT_FAILURE);
    }
}

// Same little-endian body ABI as Kernel::launch: four u32, f32, alignment
// padding and three 64-bit GPU addresses. Any remaining segment bytes are zero.
struct args {
    uint32_t rows, width, weighted, round_bf16;
    float eps;
    uint32_t pad;
    void *x, *gamma, *y;
};
_Static_assert(sizeof(struct args) == 48 && offsetof(struct args, x) == 24, "gfx1151 ABI");

void harness_open(const void *a, size_t na, const void *b, size_t nb) {
    if (getenv("HALO_ASYNC_DISPATCH")) fail("HALO_ASYNC_DISPATCH must be unset");
    check(loom_hsa_open(&d));
    for (unsigned i = 0; i < 2; ++i) {
        uint32_t size = 0;
        check(loom_hsa_load(d, i ? b : a, i ? nb : na, "inkling_rms_norm",
                            "inkling_rms_norm.kd", &k[i], &size));
        if (size < sizeof(struct args) || !(packed[i] = calloc(1, size)))
            fail("invalid kernarg segment");
    }
    check(loom_hsa_alloc(d, MAX_BYTES, &x));
    check(loom_hsa_alloc(d, 2304 * 4, &gamma));
    check(loom_hsa_alloc(d, MAX_BYTES + 2 * GUARD, &output));
}

void *harness_block(unsigned arm, unsigned rows, unsigned width, const void *host_x,
                    const void *host_gamma, unsigned n, uint64_t *ns) {
    if (arm > 1 || rows == 0 || rows > 3 || (width != 2304 && width != 37) || !n)
        fail("invalid block");
    const size_t bytes = rows * width * 4;
    uint8_t *base = output, *y = base + GUARD;
    memcpy(x, host_x, bytes);
    memcpy(gamma, host_gamma, width * 4);
    memset(base, 0xa5, MAX_BYTES + 2 * GUARD);
    memset(y, 0xff, bytes); // NaN poison: an omitted store cannot inherit arm A's answer.
    const struct args args = { rows, width, 1, 0, 1e-6f, 0, x, gamma, y };
    memcpy(packed[arm], &args, sizeof(args));
    const uint16_t group[3] = {32, 1, 1};
    const uint32_t grid[3] = {rows * 32, 1, 1};
    kernel *root = k[arm];
    const uint8_t *body = packed[arm];
    if (!ns) {
        for (unsigned i = 0; i < n; ++i)
            loom_hsa_launch(d, root, body, group, grid, 1);
    } else {
        for (unsigned i = 0; i < n; ++i) {
            struct timespec t0, t1;
            int s0 = clock_gettime(CLOCK_MONOTONIC, &t0);
            loom_hsa_launch(d, root, body, group, grid, 1);
            int s1 = clock_gettime(CLOCK_MONOTONIC, &t1);
            if (s0 || s1) fail("CLOCK_MONOTONIC failed");
            int64_t dt = (t1.tv_sec - t0.tv_sec) * INT64_C(1000000000) + t1.tv_nsec - t0.tv_nsec;
            if (dt <= 0) fail("non-positive synchronous latency");
            ns[i] = (uint64_t)dt;
        }
    }
    // The synchronous wait has returned. No clocked region includes these checks.
    if (memcmp(x, host_x, bytes) || memcmp(gamma, host_gamma, width * 4))
        fail("input or gamma changed");
    for (size_t i = 0; i < MAX_BYTES + 2 * GUARD; ++i)
        if ((i < GUARD || i >= GUARD + bytes) && base[i] != 0xa5) fail("output guard changed");
    for (size_t i = 0; i < bytes; i += 4) {
        uint32_t word;
        memcpy(&word, y + i, 4);
        if ((word & 0x7f800000u) == 0x7f800000u) fail("nonfinite or unwritten output");
    }
    return y;
}

void harness_close(void) {
    loom_hsa_free(d, output);
    loom_hsa_free(d, gamma);
    loom_hsa_free(d, x);
    for (unsigned i = 0; i < 2; ++i) {
        free(packed[i]);
        loom_hsa_unload(d, k[i]);
    }
    loom_hsa_close(d);
}
