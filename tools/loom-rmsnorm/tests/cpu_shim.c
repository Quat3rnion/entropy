// CPU test double for raw HSA. Never linked into a measurement executable.
#include "../shim.h"
#include <assert.h>
#include <stdlib.h>
#include <string.h>

struct kernel { int calls; int flip_bit; };
static kernel roots[2];
int cpu_launches(int arm) { return roots[arm].calls; }
result loom_hsa_open(device **d) { *d = NULL; return (result){0}; }
void loom_hsa_close(device *d) { (void)d; }
result loom_hsa_alloc(device *d, size_t n, void **p) {
    (void)d; *p = calloc(1, n); assert(*p); return (result){0};
}
void loom_hsa_free(device *d, void *p) { (void)d; free(p); }
result loom_hsa_load(device *d, const void *code, size_t n, const char *name,
                     const char *desc, kernel **k, uint32_t *s) {
    (void)d; assert(n && !strcmp(name,"inkling_rms_norm") && !strcmp(desc,"inkling_rms_norm.kd"));
    char tag = ((const char *)code)[n-1];
    *k = &roots[tag != 'A']; (*k)->flip_bit = tag == 'X'; *s = 128; return (result){0};
}
void loom_hsa_unload(device *d, kernel *k) { (void)d; (void)k; }
void loom_hsa_launch(device *d, kernel *k, const uint8_t *p, const uint16_t group[3],
                     const uint32_t grid[3], uint32_t dims) {
    (void)d;
    uint32_t words[6]; float *ptrs[3];
    memcpy(words, p, 24); memcpy(ptrs, p+24, 24);
    assert(words[2]==1 && words[3]==0 && words[4]==0x358637bd && words[5]==0);
    for (int i=48; i<128; i++) assert(!p[i]);
    assert(dims==1 && group[0]==32 && grid[0]==32*words[0]);
    assert(group[1]==1 && group[2]==1 && grid[1]==1 && grid[2]==1);
    for (unsigned i=0; i<words[0]*words[1]; i++)
        ptrs[2][i]=ptrs[0][i]*ptrs[1][i%words[1]];
    if (k->flip_bit) ((unsigned char *)ptrs[2])[0] ^= 1;
    k->calls++;
}
