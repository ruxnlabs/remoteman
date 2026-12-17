#ifndef REMOTEMAN_HID_DESCRIPTOR_H
#define REMOTEMAN_HID_DESCRIPTOR_H

#include "protocol.h"

/* VHF_CONFIG_INIT takes a PUCHAR. The descriptor has device lifetime. */
static unsigned char RmHidReportDescriptor[] = {
    /* Collection 1: Absolute mouse (ID 1 = position+buttons, ID 3 = buttons+wheels). */
    0x05, 0x01,                    /* Generic Desktop */
    0x09, 0x02,                    /* Mouse */
    0xa1, 0x01,                    /* Application */
    0x09, 0x01,                    /* Pointer */
    0xa1, 0x00,                    /* Physical */

    0x85, RM_HID_MOUSE_ID,
    0x05, 0x09,                    /* Button */
    0x19, 0x01, 0x29, 0x05,        /* Buttons 1..5 */
    0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x05,
    0x81, 0x02,                    /* Five one-bit variables */
    0x75, 0x03, 0x95, 0x01,
    0x81, 0x03,                    /* Three constant bits */
    0x05, 0x01,                    /* Generic Desktop */
    0x09, 0x30, 0x09, 0x31,        /* X, Y */
    0x15, 0x00, 0x26, 0xff, 0x7f,  /* 0..32767 */
    0x75, 0x10, 0x95, 0x02,
    0x81, 0x02,                    /* Two absolute 16-bit variables */
    0x75, 0x08, 0x95, 0x01,
    0x81, 0x03,                    /* Reserved wheel byte */

    /* Each value usage occurs once in this mouse collection. Windows
     * must find a single set of X/Y capabilities, one vertical wheel
     * and one AC Pan. Both reports carry the full button mask at offset 1. */
    0x85, RM_HID_BUTTONS_ID,
    0x05, 0x09,                    /* Button */
    0x19, 0x01, 0x29, 0x05,        /* Buttons 1..5 */
    0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x05,
    0x81, 0x02,                    /* Five one-bit variables */
    0x75, 0x03, 0x95, 0x01,
    0x81, 0x03,                    /* Three constant bits */
    0x05, 0x01,                    /* Generic Desktop */
    0x75, 0x08, 0x95, 0x04,
    0x81, 0x03,                    /* No position on a button or wheel update */
    0x09, 0x38,                    /* Vertical wheel, zero for cleanup */
    0x15, 0x81, 0x25, 0x7f,        /* -127..127 */
    0x75, 0x08, 0x95, 0x01,
    0x81, 0x06,                    /* Relative, 8 bits */
    0x05, 0x0c,                    /* Consumer */
    0x0a, 0x38, 0x02,              /* AC Pan (horizontal wheel) */
    0x15, 0x81, 0x25, 0x7f,        /* -127..127 */
    0x75, 0x08, 0x95, 0x01,
    0x81, 0x06,                    /* Relative, 8 bits */
    0xc0, 0xc0,

    /* Collection 2: NKRO keyboard (ID 2 = 8 modifiers + 4 pad bits + 148 key bits).
     * Bit u (for usage 0x04..0x97) sits at byte 2 + (u >> 3), bit (u & 7).
     * Legacy RMH2/RMH3 6KRO reports are expanded into this bitmap by the driver. */
    0x05, 0x01,                    /* Generic Desktop */
    0x09, 0x06,                    /* Keyboard */
    0xa1, 0x01,                    /* Application */
    0x85, RM_HID_KEYBOARD_ID,
    0x05, 0x07,                    /* Keyboard/Keypad */
    0x19, 0xe0, 0x29, 0xe7,        /* Modifiers */
    0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08,
    0x81, 0x02,                    /* Eight one-bit variables */
    0x75, 0x04, 0x95, 0x01,
    0x81, 0x03,                    /* Four constant bits for reserved usages 0x00..0x03 */
    0x19, 0x04, 0x29, 0x97,        /* Usages 0x04..0x97 (148 keys) */
    0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x94,        /* 148 one-bit variables (0x94 = 148) */
    0x81, 0x02,                    /* Data, Variable, Absolute (NKRO bitmap) */
    0xc0,

    /* Collection 3: Relative mouse (ID 4 = buttons + dx/dy + vertical wheel + AC Pan).
     * A second mouse needs its own top-level collection. Repeating X/Y
     * in the first mouse breaks Windows mouse enumeration. */
    0x05, 0x01,                    /* Generic Desktop */
    0x09, 0x02,                    /* Mouse */
    0xa1, 0x01,                    /* Application */
    0x09, 0x01,                    /* Pointer */
    0xa1, 0x00,                    /* Physical */
    0x85, RM_HID_RELATIVE_ID,
    0x05, 0x09,                    /* Button */
    0x19, 0x01, 0x29, 0x05,        /* Buttons 1..5 */
    0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x05,
    0x81, 0x02,                    /* Five one-bit variables */
    0x75, 0x03, 0x95, 0x01,
    0x81, 0x03,                    /* Three constant bits */
    0x05, 0x01,                    /* Generic Desktop */
    0x09, 0x30, 0x09, 0x31,        /* X, Y */
    0x16, 0x01, 0x80,              /* -32767 */
    0x26, 0xff, 0x7f,              /*  32767 */
    0x75, 0x10, 0x95, 0x02,
    0x81, 0x06,                    /* Two relative 16-bit variables */
    0x09, 0x38,                    /* Vertical wheel */
    0x15, 0x81, 0x25, 0x7f,        /* -127..127 */
    0x75, 0x08, 0x95, 0x01,
    0x81, 0x06,                    /* Relative, 8 bits */
    0x05, 0x0c,                    /* Consumer */
    0x0a, 0x38, 0x02,              /* AC Pan (horizontal wheel) */
    0x15, 0x81, 0x25, 0x7f,        /* -127..127 */
    0x75, 0x08, 0x95, 0x01,
    0x81, 0x06,                    /* Relative, 8 bits */
    0xc0, 0xc0,

    /* Collection 4: Consumer Control (ID 5 = 7 media/volume buttons). */
    0x05, 0x0c,                    /* Consumer */
    0x09, 0x01,                    /* Consumer Control */
    0xa1, 0x01,                    /* Application */
    0x85, RM_HID_CONSUMER_ID,
    0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x07,        /* Seven one-bit buttons */
    0x09, 0xe2,                    /* Mute */
    0x09, 0xe9,                    /* Volume Increment */
    0x09, 0xea,                    /* Volume Decrement */
    0x09, 0xcd,                    /* Play/Pause */
    0x09, 0xb5,                    /* Scan Next Track */
    0x09, 0xb6,                    /* Scan Previous Track */
    0x09, 0xb7,                    /* Stop */
    0x81, 0x02,                    /* Data, Variable, Absolute */
    0x75, 0x01, 0x95, 0x01,
    0x81, 0x03,                    /* One constant bit */
    0xc0
};

#endif
