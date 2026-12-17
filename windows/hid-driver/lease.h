#ifndef REMOTEMAN_HID_LEASE_H
#define REMOTEMAN_HID_LEASE_H

#include <stdint.h>
#include <string.h>
#include "releases.h"

/* Interrupt time and WDF relative due times both use 100 ns units. */
#define RM_HID_LEASE_TICKS (RM_HID_LEASE_MS * 10000ull)

typedef struct {
    enum { RM_HID_CLOSED, RM_HID_NEEDS_BEGIN, RM_HID_READY } state;
    uint64_t renewed;
    int relative;
    int v4;
    int release_only;
    RM_HID_RELEASES pending;
} RM_HID_LEASE;

static inline void
rm_hid_lease_open(RM_HID_LEASE *lease)
{
    RM_HID_LEASE fresh = {0};
    fresh.state = RM_HID_NEEDS_BEGIN;
    *lease = fresh;
}

static inline int
rm_hid_lease_begin(RM_HID_LEASE *lease, const unsigned char *input, size_t length)
{
    if (lease->state != RM_HID_NEEDS_BEGIN || input == NULL || length != RM_HID_BEGIN_SIZE)
        return 0;
    if (memcmp(input, RM_HID_BEGIN_MAGIC_V4, RM_HID_BEGIN_SIZE) == 0) {
        lease->relative = 1;
        lease->v4 = 1;
    } else if (memcmp(input, RM_HID_BEGIN_MAGIC_V3, RM_HID_BEGIN_SIZE) == 0) {
        lease->relative = 1;
    } else if (memcmp(input, RM_HID_BEGIN_MAGIC_V2, RM_HID_BEGIN_SIZE) != 0) {
        return 0;
    }
    lease->state = RM_HID_READY;
    return 1;
}

/* Check the writer's negotiated capabilities and mouse ownership before
 * VHF sees a 9-byte SUBMIT report. Only a release on the owning mouse ends a drag. */
static inline unsigned int
rm_hid_lease_report_size(const RM_HID_LEASE *lease, const unsigned char *input, size_t length)
{
    unsigned int size;
    unsigned char mouse;

    if (lease->state != RM_HID_READY)
        return 0;
    size = rm_hid_report_size_ex(input, length, lease->v4);
    if (!size || (input[0] == RM_HID_RELATIVE_ID && !lease->relative))
        return 0;
    if (lease->release_only && !rm_hid_neutral_report(input, length))
        return 0;
    mouse = rm_hid_mouse_release_id(input[0]);
    if (mouse && lease->pending.mouse[0] && mouse != lease->pending.mouse[0] &&
        (input[1] || lease->release_only))
        return 0;
    return size;
}

/* Validate a 21-byte NKRO report for an RMH4 writer. */
static inline unsigned int
rm_hid_lease_nkro_size(const RM_HID_LEASE *lease, const unsigned char *input, size_t length)
{
    unsigned int size;

    if (lease->state != RM_HID_READY || !lease->v4)
        return 0;
    size = rm_hid_nkro_report_size(input, length);
    if (!size)
        return 0;
    if (lease->release_only && !rm_hid_neutral_report(input, length))
        return 0;
    return size;
}

static inline int
rm_hid_lease_held(const RM_HID_LEASE *lease)
{
    return lease->pending.mouse[0] || lease->pending.keyboard[0] || lease->pending.consumer[0];
}

/* Only a hold has a deadline. Use elapsed time so a counter wrap is safe. */
static inline uint64_t
rm_hid_lease_remaining(const RM_HID_LEASE *lease, uint64_t now)
{
    uint64_t elapsed = now - lease->renewed;
    if (!rm_hid_lease_held(lease) || elapsed >= RM_HID_LEASE_TICKS)
        return 0;
    return RM_HID_LEASE_TICKS - elapsed;
}

static inline int
rm_hid_lease_expired(const RM_HID_LEASE *lease, uint64_t now)
{
    return rm_hid_lease_held(lease) && !rm_hid_lease_remaining(lease, now);
}

/* A malformed request cannot extend an existing hold. Leave time to send
 * the correct release, and accept a fresh trial after a neutral report. */
static inline void
rm_hid_lease_rejected(RM_HID_LEASE *lease)
{
    if (rm_hid_lease_held(lease))
        lease->release_only = 1;
}

/* NULL denotes a heartbeat. If VHF accepted a report across the deadline,
 * account for its effects before revoking, even if it ended the last hold. */
static inline int
rm_hid_lease_renew_len(RM_HID_LEASE *lease, const unsigned char *accepted,
                       size_t length, uint64_t now)
{
    int expired;

    if (lease->state != RM_HID_READY)
        return 0;
    expired = rm_hid_lease_expired(lease, now);
    if (accepted != NULL)
        rm_hid_record_success_len(&lease->pending, accepted, length);
    if (expired) {
        lease->state = RM_HID_CLOSED;
        return 0;
    }
    if (!rm_hid_lease_held(lease)) {
        lease->renewed = 0;
        lease->release_only = 0;
    } else if (!lease->release_only) {
        lease->renewed = now;
    }
    return 1;
}

static inline int
rm_hid_lease_renew(RM_HID_LEASE *lease, const unsigned char *accepted, uint64_t now)
{
    return rm_hid_lease_renew_len(lease, accepted, accepted != NULL ? RM_HID_INPUT_SIZE : 0, now);
}

/* A drag ends before keyboard modifiers and consumer keys. Attempt all even on failure. */
static inline int
rm_hid_lease_end(RM_HID_LEASE *lease,
                 int (*submit)(void *, unsigned char *, size_t), void *context)
{
    RM_HID_LEASE closed = {0};
    int ok = 1;

    if (lease->pending.mouse[0] &&
        !submit(context, lease->pending.mouse, RM_HID_INPUT_SIZE))
        ok = 0;
    if (lease->pending.keyboard[0] &&
        !submit(context, lease->pending.keyboard, RM_HID_NKRO_INPUT_SIZE))
        ok = 0;
    if (lease->pending.consumer[0] &&
        !submit(context, lease->pending.consumer, RM_HID_INPUT_SIZE))
        ok = 0;
    *lease = closed;
    return ok;
}

#endif
