#ifndef REMOTEMAN_HID_RELEASES_H
#define REMOTEMAN_HID_RELEASES_H

#include "protocol.h"

/* Start each writer with all buffers zeroed. ID zero means nothing held. */
typedef struct {
    unsigned char mouse[RM_HID_INPUT_SIZE];
    unsigned char keyboard[RM_HID_NKRO_INPUT_SIZE];
    unsigned char consumer[RM_HID_INPUT_SIZE];
} RM_HID_RELEASES;

/* IDs 1 and 3 share buttons. ID 4 belongs to a different mouse. */
static inline unsigned char
rm_hid_mouse_release_id(unsigned char id)
{
    if (id == RM_HID_MOUSE_ID || id == RM_HID_BUTTONS_ID)
        return RM_HID_BUTTONS_ID;
    return id == RM_HID_RELATIVE_ID ? RM_HID_RELATIVE_ID : 0;
}

/* During recovery neither pointer motion nor a wheel step is legal. */
static inline int
rm_hid_neutral_report(const unsigned char *input, size_t length)
{
    size_t i;

    if (input == NULL)
        return 0;
    if (length == RM_HID_NKRO_INPUT_SIZE) {
        if (input[0] != RM_HID_KEYBOARD_ID)
            return 0;
    } else if (length == RM_HID_INPUT_SIZE) {
        if (input[0] != RM_HID_BUTTONS_ID && input[0] != RM_HID_RELATIVE_ID &&
            input[0] != RM_HID_KEYBOARD_ID && input[0] != RM_HID_CONSUMER_ID)
            return 0;
    } else {
        return 0;
    }
    for (i = 1; i < length; ++i) {
        if (input[i] != 0)
            return 0;
    }
    return 1;
}

/* Only record accepted reports. Button-free motion on the other mouse
 * cannot release the owner. Never retain coordinates, deltas or wheels. */
static inline void
rm_hid_record_success_len(RM_HID_RELEASES *pending, const unsigned char *input, size_t length)
{
    unsigned char mouse = rm_hid_mouse_release_id(input[0]);
    size_t i;

    if (mouse) {
        if (input[1])
            pending->mouse[0] = mouse;
        else if (pending->mouse[0] == mouse)
            pending->mouse[0] = 0;
        for (i = 1; i < RM_HID_INPUT_SIZE; ++i)
            pending->mouse[i] = 0;
    } else if (input[0] == RM_HID_KEYBOARD_ID) {
        pending->keyboard[0] = 0;
        for (i = 1; i < RM_HID_NKRO_INPUT_SIZE; ++i)
            pending->keyboard[i] = 0;
        for (i = 1; i < length; ++i) {
            if (input[i] != 0) {
                pending->keyboard[0] = RM_HID_KEYBOARD_ID;
                break;
            }
        }
    } else if (input[0] == RM_HID_CONSUMER_ID) {
        pending->consumer[0] = input[1] ? RM_HID_CONSUMER_ID : 0;
        for (i = 1; i < RM_HID_INPUT_SIZE; ++i)
            pending->consumer[i] = 0;
    }
}

static inline void
rm_hid_record_success(RM_HID_RELEASES *pending, const unsigned char *input)
{
    rm_hid_record_success_len(pending, input, RM_HID_INPUT_SIZE);
}

#endif
