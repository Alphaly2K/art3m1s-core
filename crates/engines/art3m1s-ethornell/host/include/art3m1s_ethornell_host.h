/* SPDX-License-Identifier: MPL-2.0 */
#ifndef ART3M1S_ETHORNELL_HOST_H
#define ART3M1S_ETHORNELL_HOST_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Arguments are NUL-terminated UTF-8 paths. Open returns NULL on failure. */
void *aeth_open(const char *root, const char *saves);
void aeth_close(void *session);
uint32_t aeth_width(void *session);
uint32_t aeth_height(void *session);
/* -1 error, 0 no new frame, 1 new frame, 2 ended. */
int32_t aeth_tick(void *session, uint32_t delta_ms);
/* Returns 0 and copies width*height*4 bytes in RGBA order, or -1 on failure. */
int32_t aeth_read_rgba(void *session, uint8_t *output, size_t length);
void aeth_set_paused(void *session, bool paused);
/* Stage pixels. Kind 1 move, 2/3 button down/up (code 1 left, 2 right,
 * 3 middle), 4/5 Windows virtual key down/up, 6 vertical wheel (value),
 * 7 cancel input. */
void aeth_input(void *session, uint32_t kind, float x, float y, int32_t code, float value);
/* The calling thread owns this pointer until its next error. */
const char *aeth_last_error(void);
/* Attach a stage-sized BGRA IOSurface. The Host retains it through detach. */
int32_t aeth_attach_iosurface(void *session, void *surface, uint32_t width, uint32_t height);
void aeth_detach_iosurface(void *session);
int32_t aeth_present(void *session);

#endif
