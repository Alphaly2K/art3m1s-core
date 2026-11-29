#include "art3m1s_projected_host_v1.h"
#include <CoreFoundation/CoreFoundation.h>
#include <IOSurface/IOSurface.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static IOSurfaceRef create_surface(int size) {
    int format = 0x42475241;
    int bytes = 4;
    const void *keys[] = {kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfacePixelFormat,
                          kIOSurfaceBytesPerElement};
    const void *values[] = {CFNumberCreate(NULL, kCFNumberIntType, &size),
        CFNumberCreate(NULL, kCFNumberIntType, &size),
        CFNumberCreate(NULL, kCFNumberIntType, &format),
        CFNumberCreate(NULL, kCFNumberIntType, &bytes)};
    CFDictionaryRef config = CFDictionaryCreate(NULL, keys, values, 4,
        &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    for (int i = 0; i < 4; ++i) CFRelease(values[i]);
    IOSurfaceRef surface = IOSurfaceCreate(config);
    CFRelease(config);
    assert(surface);
    return surface;
}

static void require_pixel(const uint8_t *pixel, const uint8_t *bgra) {
    if (memcmp(pixel, bgra, 4)) {
        fprintf(stderr, "expected BGRA (%u,%u,%u,%u), got (%u,%u,%u,%u)\n",
            bgra[0], bgra[1], bgra[2], bgra[3], pixel[0], pixel[1], pixel[2], pixel[3]);
        abort();
    }
}

int main(void) {
    const Art3m1sProjectedHostV1 *api = art3m1s_projected_host_v1();
    assert(api && api->version == 1 && api->struct_size == sizeof(*api));
    void *context = api->create();
    assert(context);
    uint8_t texels[16] = {16, 64, 192, 255, 16, 64, 192, 255,
                          16, 64, 192, 255, 16, 64, 192, 255};
    Art3m1sProjectedTextureV1 texture = {2, 2, texels, sizeof(texels)};
    Art3m1sProjectedTriangleV1 triangle = {
        .vertices = {
            {{-0.5f, -0.5f, 0.0f}, 1.0f, 0xffffffff, {0.0f, 0.0f}},
            {{7.5f, -0.5f, 0.0f}, 1.0f, 0xffffffff, {1.0f, 0.0f}},
            {{-0.5f, 7.5f, 0.0f}, 0.5f, 0xffffffff, {0.0f, 1.0f}},
        },
        .clipped = 1, .clip = {1, 1, 5, 5}, .filter = 1, .address = {1, 0},
    };
    Art3m1sProjectedFrameV1 frame = {8, 8, &triangle, 1, &texture, 1};
    uint8_t pixels[8 * 8 * 4];
    assert(api->draw(context, 2, &frame, pixels, sizeof(pixels) - 1) != 0);
    assert(api->draw(context, 2, &frame, pixels, sizeof(pixels)) == 0);
    require_pixel(&pixels[(2 * 8 + 2) * 4], texels);
    require_pixel(pixels, (uint8_t[4]){0, 0, 0, 0});
    for (int i = 0; i < 4; ++i) texels[4 * i] = 144;
    assert(api->draw(context, 2, &frame, pixels, sizeof(pixels)) == 0);
    require_pixel(&pixels[(2 * 8 + 2) * 4], texels);

    for (int size = 8; size <= 16; size *= 2) {
        IOSurfaceRef surface = create_surface(size);
        assert(api->attach(context, surface, size, size) == 0);
        assert(api->draw(context, 1, &frame, NULL, 0) == 0);
        assert(IOSurfaceLock(surface, kIOSurfaceLockReadOnly, NULL) == 0);
        const uint8_t *base = IOSurfaceGetBaseAddress(surface);
        const size_t stride = IOSurfaceGetBytesPerRow(surface);
        const size_t coord = size / 4;
        require_pixel(base + coord * stride + coord * 4, texels);
        IOSurfaceUnlock(surface, kIOSurfaceLockReadOnly, NULL);
        assert(api->attach(context, NULL, 0, 0) == 0);
        CFRelease(surface);
    }
    api->destroy(context);
    puts("projected Host passed Metal readback, texture update and IOSurface rebind");
}
