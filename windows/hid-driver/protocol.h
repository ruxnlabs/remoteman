#ifndef REMOTEMAN_HID_PROTOCOL_H
#define REMOTEMAN_HID_PROTOCOL_H

#include <stddef.h>
#include <stdint.h>

#define RM_HID_DEVICE_PATH          L"\\\\.\\RemotemanHidLab"
/* {6C7D4E92-8B1F-4A53-9E2C-7A3D1F08B45E} */
#define RM_HID_INTERFACE_GUID_INIT \
    { 0x6c7d4e92u, 0x8b1fu, 0x4a53u, { 0x9eu, 0x2cu, 0x7au, 0x3du, 0x1fu, 0x08u, 0xb4u, 0x5eu } }

/* Virtual VHF identifiers (non-USB-IF private VID, ASCII "RM" PID, version 0.1.0.5). */
#define RM_HID_VENDOR_ID            0xFFFEu
#define RM_HID_PRODUCT_ID           0x524Du
#define RM_HID_VERSION_BCD          0x0105u
#define RM_HID_DRIVER_VERSION       0x00010005u

/* Buffered write-access IOCTLs. SUBMIT/BEGIN/HEARTBEAT/SUBMIT_NKRO return no output. */
#define RM_HID_IOCTL_SUBMIT         0x0022A000u
#define RM_HID_IOCTL_BEGIN          0x0022A004u
#define RM_HID_IOCTL_HEARTBEAT      0x0022A008u
#define RM_HID_IOCTL_INFO           0x0022A00Cu
#define RM_HID_IOCTL_SUBMIT_NKRO    0x0022A010u

#define RM_HID_BEGIN_SIZE           4u
#define RM_HID_BEGIN_MAGIC_V2       "RMH2"  /* Four bytes, no terminator */
#define RM_HID_BEGIN_MAGIC_V3       "RMH3"
#define RM_HID_BEGIN_MAGIC_V4       "RMH4"
#define RM_HID_LEASE_MS             2000u

/* Feature flags returned by RM_HID_IOCTL_INFO. */
#define RM_HID_FEAT_ABSOLUTE        (1u << 0)
#define RM_HID_FEAT_KEYBOARD        (1u << 1)
#define RM_HID_FEAT_RELATIVE        (1u << 2)
#define RM_HID_FEAT_AC_PAN          (1u << 3)
#define RM_HID_FEAT_CONSUMER        (1u << 4)
#define RM_HID_FEAT_NKRO            (1u << 5)
#define RM_HID_FEAT_EXT_KEYS        (1u << 6)
#define RM_HID_FEATURES_ALL \
    (RM_HID_FEAT_ABSOLUTE | RM_HID_FEAT_KEYBOARD | RM_HID_FEAT_RELATIVE | \
     RM_HID_FEAT_AC_PAN | RM_HID_FEAT_CONSUMER | RM_HID_FEAT_NKRO | RM_HID_FEAT_EXT_KEYS)

typedef struct {
    uint32_t size;
    uint32_t max_abi;
    uint32_t driver_version;
    uint32_t features;
    uint32_t lease_ms;
    uint32_t vhf_vid_pid;
    uint32_t submit_errors;
    uint32_t last_vhf_status;
} RM_HID_INFO;

#define RM_HID_INFO_SIZE            32u

/* SUBMIT always takes nine bytes. SUBMIT_NKRO takes 21 bytes. HEARTBEAT takes no input. */
#define RM_HID_INPUT_SIZE           9u
#define RM_HID_NKRO_INPUT_SIZE      21u
#define RM_HID_NKRO_BITMAP_BYTES    19u
#define RM_HID_NKRO_MAX_USAGE       0x97u

#define RM_HID_MOUSE_ID             1u
#define RM_HID_KEYBOARD_ID          2u
#define RM_HID_BUTTONS_ID           3u
#define RM_HID_RELATIVE_ID          4u
#define RM_HID_CONSUMER_ID          5u

/* Wire lengths passed to VHF (including the leading report ID byte). */
#define RM_HID_MOUSE_REPORT_SIZE    7u
#define RM_HID_KEYBOARD_REPORT_SIZE 21u
#define RM_HID_KEYBOARD_6KRO_SIZE   9u
#define RM_HID_BUTTONS_REPORT_SIZE  8u
#define RM_HID_RELATIVE_REPORT_SIZE 8u
#define RM_HID_CONSUMER_REPORT_SIZE 2u

/* Consumer Control button bits (Report ID 5, byte 1). */
#define RM_HID_CONSUMER_MUTE        (1u << 0)
#define RM_HID_CONSUMER_VOL_UP      (1u << 1)
#define RM_HID_CONSUMER_VOL_DOWN    (1u << 2)
#define RM_HID_CONSUMER_PLAY_PAUSE  (1u << 3)
#define RM_HID_CONSUMER_NEXT_TRACK  (1u << 4)
#define RM_HID_CONSUMER_PREV_TRACK  (1u << 5)
#define RM_HID_CONSUMER_STOP        (1u << 6)
#define RM_HID_CONSUMER_MASK        0x7Fu

/* Page 7 selectors accepted by RMH2/RMH3. Modifiers have their own bitmap. */
static inline int
rm_hid_key_usage(unsigned char usage)
{
    return (usage >= 0x04 && usage <= 0x65) ||
           (usage >= 0x68 && usage <= 0x73) ||  /* F13..F24 */
           (usage >= 0x7f && usage <= 0x81) ||  /* Legacy Page 7 Mute/Vol (compat) */
           (usage >= 0x87 && usage <= 0x8b);    /* International 1..5 */
}

/* Extended Page 7 selectors accepted by RMH4 (adds Apple Keypad '=', JIS/Int/LANG). */
static inline int
rm_hid_key_usage_v4(unsigned char usage)
{
    return rm_hid_key_usage(usage) ||
           usage == 0x67 ||                     /* Keypad '=' (Apple keyboards) */
           usage == 0x85 ||                     /* Keypad Comma */
           (usage >= 0x8c && usage <= 0x91);    /* International 6..9, LANG 1..2 */
}

/*
 * Validate a 9-byte SUBMIT payload. Returns the VHF report byte length
 * (or RM_HID_KEYBOARD_6KRO_SIZE for ID 2, which the driver expands to the
 * 21-byte NKRO wire report), or zero to reject.
 *
 * When allow_v4 is zero (RMH2/RMH3), ID 5, AC Pan in byte 7, and extended
 * v4 key usages are rejected, preserving exact 0.1.0.4 wire semantics.
 */
static inline unsigned int
rm_hid_report_size_ex(const unsigned char *input, size_t length, int allow_v4)
{
    size_t i, j;

    if (length != RM_HID_INPUT_SIZE || input == NULL)
        return 0;

    switch (input[0]) {
    case RM_HID_MOUSE_ID:
        /* Buttons, unsigned LE X/Y (0..32767), three zeros. Wheel uses ID 3. */
        if ((input[1] & 0xe0u) || ((input[3] | input[5]) & 0x80u) ||
            input[6] != 0 || input[7] != 0 || input[8] != 0)
            return 0;
        return RM_HID_MOUSE_REPORT_SIZE;

    case RM_HID_BUTTONS_ID:
        /* Buttons, vertical wheel (byte 6) and optional v4 AC Pan (byte 7). */
        if ((input[1] & 0xe0u) || input[6] == 0x80u || input[8] != 0)
            return 0;
        if (allow_v4) {
            if (input[7] == 0x80u)
                return 0;
        } else if (input[7] != 0) {
            return 0;
        }
        for (i = 2; i < 6; ++i) {
            if (input[i] != 0)
                return 0;
        }
        return RM_HID_BUTTONS_REPORT_SIZE;

    case RM_HID_RELATIVE_ID:
        /* Signed LE deltas, vertical wheel (byte 6) and optional v4 AC Pan (byte 7).
         * Exclude -32768 and -128 to match symmetric descriptor ranges. */
        if ((input[1] & 0xe0u) || (input[2] == 0 && input[3] == 0x80u) ||
            (input[4] == 0 && input[5] == 0x80u) || input[6] == 0x80u || input[8] != 0)
            return 0;
        if (allow_v4) {
            if (input[7] == 0x80u)
                return 0;
        } else if (input[7] != 0) {
            return 0;
        }
        return RM_HID_RELATIVE_REPORT_SIZE;

    case RM_HID_KEYBOARD_ID:
        /* All eight modifier bits are valid. Zero is an empty key slot. */
        if (input[2] != 0)
            return 0;
        for (i = 3; i < RM_HID_INPUT_SIZE; ++i) {
            if (input[i] == 0)
                continue;
            if (!(allow_v4 ? rm_hid_key_usage_v4(input[i]) : rm_hid_key_usage(input[i])))
                return 0;
            for (j = 3; j < i; ++j) {
                if (input[j] == input[i])
                    return 0;
            }
        }
        return RM_HID_KEYBOARD_6KRO_SIZE;

    case RM_HID_CONSUMER_ID:
        if (!allow_v4 || (input[1] & ~RM_HID_CONSUMER_MASK) != 0)
            return 0;
        for (i = 2; i < RM_HID_INPUT_SIZE; ++i) {
            if (input[i] != 0)
                return 0;
        }
        return RM_HID_CONSUMER_REPORT_SIZE;

    default:
        return 0;
    }
}

static inline unsigned int
rm_hid_report_size(const unsigned char *input, size_t length)
{
    return rm_hid_report_size_ex(input, length, 0);
}

/* Validate a 21-byte NKRO keyboard report (RMH4 RM_HID_IOCTL_SUBMIT_NKRO). */
static inline unsigned int
rm_hid_nkro_report_size(const unsigned char *input, size_t length)
{
    size_t byte_index;
    unsigned int bit;

    if (input == NULL || length != RM_HID_NKRO_INPUT_SIZE || input[0] != RM_HID_KEYBOARD_ID)
        return 0;

    for (byte_index = 0; byte_index < RM_HID_NKRO_BITMAP_BYTES; ++byte_index) {
        unsigned char mask = input[2 + byte_index];
        if (mask == 0)
            continue;
        for (bit = 0; bit < 8u; ++bit) {
            if (mask & (1u << bit)) {
                unsigned int usage = (unsigned int)(byte_index * 8u + bit);
                if (usage > RM_HID_NKRO_MAX_USAGE || !rm_hid_key_usage_v4((unsigned char)usage))
                    return 0;
            }
        }
    }
    return RM_HID_KEYBOARD_REPORT_SIZE;
}

/* Expand a validated 9-byte 6KRO keyboard report into the 21-byte NKRO VHF report. */
static inline void
rm_hid_expand_keyboard_6kro(const unsigned char *input,
                            unsigned char out[RM_HID_NKRO_INPUT_SIZE])
{
    size_t i;

    for (i = 0; i < RM_HID_NKRO_INPUT_SIZE; ++i)
        out[i] = 0;
    out[0] = RM_HID_KEYBOARD_ID;
    out[1] = input[1];
    for (i = 3; i < RM_HID_INPUT_SIZE; ++i) {
        unsigned char usage = input[i];
        if (usage != 0 && usage <= RM_HID_NKRO_MAX_USAGE)
            out[2u + (usage >> 3)] |= (unsigned char)(1u << (usage & 7u));
    }
}

#endif
