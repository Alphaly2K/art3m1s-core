#ifndef ART3M1S_PROJECTED_HOST_V1_H
#define ART3M1S_PROJECTED_HOST_V1_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct Art3m1sProjectedVertexV1 {
    float position[3]; /* Top-left logical pixels and normalized depth. */
    float reciprocal_w;
    uint32_t argb;
    float uv[2];
} Art3m1sProjectedVertexV1;

typedef struct Art3m1sProjectedTriangleV1 {
    Art3m1sProjectedVertexV1 vertices[3];
    uint32_t texture_index; /* UINT32_MAX selects white. */
    uint32_t filter; /* 0 point, 1 linear. */
    uint32_t address[2]; /* 0 mirror, 1 repeat. */
    uint32_t blend_mode; /* Alpha, Add, Premultiplied, Multiply, Invert, ModulateAdd. */
    uint32_t clipped;
    int32_t clip[4]; /* Left, top, exclusive right, exclusive bottom. */
} Art3m1sProjectedTriangleV1;

typedef struct Art3m1sProjectedTextureV1 {
    uint32_t width;
    uint32_t height;
    const uint8_t *bgra; /* Top-down tightly packed BGRA8. */
    size_t len;
} Art3m1sProjectedTextureV1;

typedef struct Art3m1sProjectedFrameV1 {
    uint32_t width;
    uint32_t height;
    const Art3m1sProjectedTriangleV1 *triangles; /* In drawing order. */
    size_t triangle_count;
    const Art3m1sProjectedTextureV1 *textures;
    size_t texture_count;
} Art3m1sProjectedFrameV1;

/* Calls on a context are serialized by the caller. Calls can move between threads.
 * Frame data is borrowed until draw returns. Status 0 means success. */
typedef struct Art3m1sProjectedHostV1 {
    uint32_t struct_size;
    uint32_t version;
    void *(*create)(void);
    void (*destroy)(void *context);
    /* Keep the IOSurface live through detach or destroy. NULL detaches it. */
    int32_t (*attach)(void *context, void *io_surface, uint32_t width, uint32_t height);
    /* Purpose 1 presents to the surface with NULL output. Purpose 2 reads a
     * transparent offscreen pass into width * height * 4 bytes of BGRA8. */
    int32_t (*draw)(void *context, uint32_t purpose, const Art3m1sProjectedFrameV1 *frame,
                    uint8_t *output, size_t output_len);
} Art3m1sProjectedHostV1;

/* Present in the macOS native library with Metal enabled. The table is static. */
const Art3m1sProjectedHostV1 *art3m1s_projected_host_v1(void);

#ifdef __cplusplus
}
#endif
#endif
