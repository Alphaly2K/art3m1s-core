#ifndef ART3M1S_COVER_V1_H
#define ART3M1S_COVER_V1_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum {
    ART3M1S_COVER_RFVP_NVSG = 1,
    ART3M1S_COVER_SIGLUS_G00 = 2,
    ART3M1S_COVER_SENA_IMAGE = 3,
};

/* The callback runs on the calling thread. Pixels are top-down straight RGBA8.
 * Zero width and height indicate an encoded standard image. Bytes are valid
 * only during the callback. The decoder returns 1 for success and 0 otherwise.
 * The symbol and image formats depend on the enabled engines. */
typedef void (*Art3m1sCoverImageSink)(const uint8_t *bytes, size_t len,
                                     uint32_t width, uint32_t height);
int32_t art3m1s_cover_decode_v1(uint32_t format, const uint8_t *bytes, size_t len,
                                Art3m1sCoverImageSink sink);

#ifdef __cplusplus
}
#endif

#endif
