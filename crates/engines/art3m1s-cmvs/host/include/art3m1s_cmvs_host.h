/* SPDX-License-Identifier: MPL-2.0 */
#ifndef ART3M1S_CMVS_HOST_H
#define ART3M1S_CMVS_HOST_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Arguments are NUL-terminated UTF-8 paths. Open returns NULL on failure. */
void *acmvs_open(const char *root, const char *saves);
/* Same as acmvs_open, with an optional explicit profile ID (NULL or "" auto-detects). */
void *acmvs_open_profile(const char *root, const char *saves, const char *profile);
void acmvs_close(void *session);
uint32_t acmvs_width(void *session);
uint32_t acmvs_height(void *session);
/* -1 error, 0 no new frame, 1 new frame, 2 ended. */
int32_t acmvs_tick(void *session, uint32_t delta_ms);
/* Returns 0 and copies width*height*4 bytes in RGBA order, or -1 on failure. */
int32_t acmvs_read_rgba(void *session, uint8_t *output, size_t length);
void acmvs_set_paused(void *session, bool paused);
/* Stage pixels. Kind 1 move, 2/3 button down/up (code 1 left, 2 right,
 * 3 middle, 4 back, 5 forward), 4/5 Windows virtual key down/up,
 * 6 vertical wheel (value), 7 cancel input. */
void acmvs_input(void *session, uint32_t kind, float x, float y, int32_t code, float value);
/* The calling thread owns this pointer until its next error. */
const char *acmvs_last_error(void);
/* Attach a stage-sized BGRA IOSurface. The Host retains it through detach. */
int32_t acmvs_attach_iosurface(void *session, void *surface, uint32_t width, uint32_t height);
void acmvs_detach_iosurface(void *session);
int32_t acmvs_present(void *session);

#endif
