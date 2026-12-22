// Public functions of the pinned hsa.c. Link that file as a separate TU.
#include <stddef.h>
#include <stdint.h>

typedef struct device device;
typedef struct kernel kernel;
typedef struct { const char *operation; uint32_t status; } result;
result loom_hsa_open(device **);
void loom_hsa_close(device *);
result loom_hsa_load(device *, const void *, size_t, const char *, const char *, kernel **, uint32_t *);
void loom_hsa_unload(device *, kernel *);
result loom_hsa_alloc(device *, size_t, void **);
void loom_hsa_free(device *, void *);
void loom_hsa_launch(device *, kernel *, const uint8_t *, const uint16_t[3], const uint32_t[3], uint32_t);
