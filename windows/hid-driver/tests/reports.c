/* Offline acceptance. Run "$OUT/reports" after compiling with
 * cc -std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined tests/reports.c -o "$OUT/reports"
 */
#ifdef NDEBUG
#undef NDEBUG
#endif
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <wchar.h>

#include "../descriptor.h"
#include "../releases.h"

/* Walk the actual short items, tracking globals and resetting local usages
 * at each main item. No report struct or assumed byte offsets in the driver. */
static void descriptor(void)
{
    static const int expected[][9] = {
        /* ID, page, usage range, logical range, bits, count, input flags */
        {1,  9,     1,     5,      0,     1,  1,   5, 2},
        {1,  9,    -1,    -1,      0,     1,  3,   1, 3},
        {1,  1,  0x30,  0x31,      0, 32767, 16,   2, 2},
        {1,  1,    -1,    -1,      0, 32767,  8,   1, 3},
        {3,  9,     1,     5,      0,     1,  1,   5, 2},
        {3,  9,    -1,    -1,      0,     1,  3,   1, 3},
        {3,  1,    -1,    -1,      0,     1,  8,   4, 3},
        {3,  1,  0x38,  0x38,   -127,   127,  8,   1, 6},
        {3, 12, 0x238, 0x238,   -127,   127,  8,   1, 6},
        {2,  7,  0xe0,  0xe7,      0,     1,  1,   8, 2},
        {2,  7,    -1,    -1,      0,     1,  4,   1, 3},
        {2,  7,  0x04,  0x97,      0,     1,  1, 148, 2},
        {4,  9,     1,     5,      0,     1,  1,   5, 2},
        {4,  9,    -1,    -1,      0,     1,  3,   1, 3},
        {4,  1,  0x30,  0x31, -32767, 32767, 16,   2, 6},
        {4,  1,  0x38,  0x38,   -127,   127,  8,   1, 6},
        {4, 12, 0x238, 0x238,   -127,   127,  8,   1, 6},
        {5, 12,  0xe2,  0xb7,      0,     1,  1,   7, 2},
        {5, 12,    -1,    -1,      0,     1,  1,   1, 3},
    };
    static const int consumer_usages[7] = {0xe2, 0xe9, 0xea, 0xcd, 0xb5, 0xb6, 0xb7};
    /* One X/Y pair, one wheel and one AC Pan per mouse, in distinct applications. */
    static const int application[] = {0, 1, 2, 1, 3, 4};
    int id = 0, page = 0, first = -1, last = -1, min = 0, max = 0;
    int width = 0, count = 0, depth = 0, app = 0, pointers = 0, bits[6] = {0};
    int usages[16];
    size_t usage_count = 0;
    size_t i = 0, field = 0, length = sizeof(RmHidReportDescriptor);

    assert(length <= 0xffff);
    while (i < length) {
        unsigned int tag = RmHidReportDescriptor[i++];
        unsigned int n = tag & 3u;
        assert(n <= 2 && n <= length - i);
        int v = n ? RmHidReportDescriptor[i++] : 0;
        if (n == 2)
            v |= RmHidReportDescriptor[i++] << 8;
        switch (tag) {
        case 0x05: page = v; break;
        case 0x09:
        case 0x0a:
            if (first < 0)
                first = v;
            last = v;
            assert(usage_count < 16);
            usages[usage_count++] = v;
            break;
        case 0x19: first = v; break;
        case 0x29: last = v; break;
        case 0x15: min = v >= 128 ? v - 256 : v; break;
        case 0x16: min = v >= 32768 ? v - 65536 : v; break;
        case 0x25: assert(v < 128); max = v; break;
        case 0x26: max = v; break;
        case 0x75: width = v; break;
        case 0x95: count = v; break;
        case 0x85:
            assert(v >= 1 && v <= 5 && app == application[v]);
            assert(depth == ((v == 2 || v == 5) ? 1 : 2));
            id = v;
            break;
        case 0xa1:
            assert(first == last);
            if (depth == 0) {
                ++app;
                assert(v == 1 && app <= 4);
                if (app == 4)
                    assert(page == 12 && first == 1);
                else
                    assert(page == 1 && first == (app == 2 ? 6 : 2));
            } else {
                assert((app == 1 || app == 3) && depth == 1 && page == 1 && v == 0 && first == 1);
                ++pointers;
            }
            ++depth;
            first = last = -1;
            usage_count = 0;
            break;
        case 0xc0: assert(depth > 0); --depth; break;
        case 0x81: {
            const int actual[] = {id, page, first, last, min, max, width, count, v};
            assert(app == application[id] && depth == ((id == 2 || id == 5) ? 1 : 2));
            assert(field < sizeof(expected) / sizeof(expected[0]));
            assert(memcmp(actual, expected[field], sizeof(actual)) == 0);
            if (id == 5 && v == 2) {
                assert(usage_count == 7);
                assert(memcmp(usages, consumer_usages, sizeof(consumer_usages)) == 0);
            }
            ++field;
            bits[id] += width * count;
            first = last = -1;
            usage_count = 0;
            break;
        }
        default: assert(0 && "unexpected HID item");
        }
    }
    assert(depth == 0 && app == 4 && pointers == 2);
    assert(field == sizeof(expected) / sizeof(expected[0]));
    assert(bits[1] == 48 && 1 + bits[1] / 8 == RM_HID_MOUSE_REPORT_SIZE);
    assert(bits[2] == 160 && 1 + bits[2] / 8 == RM_HID_KEYBOARD_REPORT_SIZE);
    assert(bits[3] == 56 && 1 + bits[3] / 8 == RM_HID_BUTTONS_REPORT_SIZE);
    assert(bits[4] == 56 && 1 + bits[4] / 8 == RM_HID_RELATIVE_REPORT_SIZE);
    assert(bits[5] == 8 && 1 + bits[5] / 8 == RM_HID_CONSUMER_REPORT_SIZE);
}

static void validation(void)
{
    static const unsigned char extra_v2_keys[] = {
        0x68, 0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x6f, 0x70, 0x71, 0x72, 0x73,
        0x7f, 0x80, 0x81, 0x87, 0x88, 0x89, 0x8a, 0x8b,
    };
    static const unsigned char extra_v4_keys[] = {
        0x67, 0x85, 0x8c, 0x8d, 0x8e, 0x8f, 0x90, 0x91,
    };
    const unsigned char mouse[9] = {1, 31, 255, 127, 255, 127};
    const unsigned char keys[9] = {2, 255, 0, 4, 0x65, 0x68, 0x73, 0x80, 0x8b};
    const unsigned char buttons[9] = {3, 31};
    const unsigned char buttons_pan[9] = {3, 31, 0, 0, 0, 0, 127, 129, 0};
    const unsigned char relative[9] = {4, 31, 1, 128, 255, 127, 129};
    const unsigned char relative_pan[9] = {4, 31, 1, 128, 255, 127, 129, 127, 0};
    const unsigned char consumer[9] = {5, 0x7f};
    unsigned char b[9] = {0};

    assert(RM_HID_INPUT_SIZE == 9 && RM_HID_NKRO_INPUT_SIZE == 21);
    assert(RM_HID_IOCTL_SUBMIT == 0x0022a000u && RM_HID_IOCTL_BEGIN == 0x0022a004u);
    assert(RM_HID_IOCTL_HEARTBEAT == 0x0022a008u && RM_HID_IOCTL_INFO == 0x0022a00cu);
    assert(RM_HID_IOCTL_SUBMIT_NKRO == 0x0022a010u && sizeof(RM_HID_INFO) == RM_HID_INFO_SIZE);
    assert(RM_HID_BEGIN_SIZE == 4 && RM_HID_LEASE_MS == 2000u);
    assert(strcmp(RM_HID_BEGIN_MAGIC_V2, "RMH2") == 0);
    assert(strcmp(RM_HID_BEGIN_MAGIC_V3, "RMH3") == 0);
    assert(strcmp(RM_HID_BEGIN_MAGIC_V4, "RMH4") == 0);
    assert(wcscmp(RM_HID_DEVICE_PATH, L"\\\\.\\RemotemanHidLab") == 0);

    assert(!rm_hid_report_size(NULL, 9));
    assert(!rm_hid_report_size(keys, (size_t)-1));
    for (size_t n = 0; n <= 22; ++n) {
        assert(rm_hid_report_size(mouse, n) == (n == 9 ? 7u : 0u));
        assert(rm_hid_report_size(keys, n) == (n == 9 ? 9u : 0u));
        assert(rm_hid_report_size(buttons, n) == (n == 9 ? 8u : 0u));
        assert(rm_hid_report_size(relative, n) == (n == 9 ? 8u : 0u));
        assert(rm_hid_report_size(consumer, n) == 0u);
        assert(rm_hid_report_size_ex(consumer, n, 1) == (n == 9 ? 2u : 0u));
        assert(rm_hid_report_size(buttons_pan, n) == 0u);
        assert(rm_hid_report_size_ex(buttons_pan, n, 1) == (n == 9 ? 8u : 0u));
        assert(rm_hid_report_size(relative_pan, n) == 0u);
        assert(rm_hid_report_size_ex(relative_pan, n, 1) == (n == 9 ? 8u : 0u));
    }

    /* Exercise every little-endian bit pattern on each signed axis. */
    for (size_t axis = 2; axis <= 4; axis += 2) {
        memcpy(b, relative, sizeof(b));
        for (unsigned int word = 0; word <= 0xffff; ++word) {
            b[axis] = (unsigned char)word;
            b[axis + 1] = (unsigned char)(word >> 8);
            assert(rm_hid_report_size(b, 9) == (word == 0x8000 ? 0u : 8u));
        }
    }

    for (unsigned int v = 0; v <= 255; ++v) {
        memset(b, 0, sizeof(b));
        b[0] = (unsigned char)v;
        assert(rm_hid_report_size(b, 9) ==
               (v == 1 ? 7u : (v == 3 || v == 4) ? 8u : v == 2 ? 9u : 0u));
        assert(rm_hid_report_size_ex(b, 9, 1) ==
               (v == 1 ? 7u : (v == 3 || v == 4) ? 8u : v == 2 ? 9u : v == 5 ? 2u : 0u));

        int key_v2 = (v >= 4 && v <= 0x65) || memchr(extra_v2_keys, (int)v, sizeof(extra_v2_keys));
        int key_v4 = key_v2 || memchr(extra_v4_keys, (int)v, sizeof(extra_v4_keys));
        assert(rm_hid_key_usage((unsigned char)v) == key_v2);
        assert(rm_hid_key_usage_v4((unsigned char)v) == key_v4);

        for (size_t i = 1; i < 9; ++i) {
            unsigned char one[9] = {1};
            one[i] = (unsigned char)v;
            int valid = i == 1 ? v <= 31 : (i == 3 || i == 5) ? v <= 127 :
                        i >= 6 ? v == 0 : 1;
            assert(rm_hid_report_size(one, 9) == (valid ? 7u : 0u));

            one[0] = 2;
            int valid2 = i == 1 || v == 0 || (i >= 3 && key_v2);
            int valid4 = i == 1 || v == 0 || (i >= 3 && key_v4);
            assert(rm_hid_report_size(one, 9) == (valid2 ? 9u : 0u));
            assert(rm_hid_report_size_ex(one, 9, 1) == (valid4 ? 9u : 0u));

            one[0] = 3;
            valid2 = i == 1 ? v <= 31 : i == 6 ? v != 128 : v == 0;
            valid4 = i == 1 ? v <= 31 : (i == 6 || i == 7) ? v != 128 : v == 0;
            assert(rm_hid_report_size(one, 9) == (valid2 ? 8u : 0u));
            assert(rm_hid_report_size_ex(one, 9, 1) == (valid4 ? 8u : 0u));

            one[0] = 4;
            valid2 = i == 1 ? v <= 31 : i >= 7 ? v == 0 :
                     (i == 3 || i == 5 || i == 6) ? v != 128 : 1;
            valid4 = i == 1 ? v <= 31 : i == 8 ? v == 0 :
                     (i == 3 || i == 5 || i == 6 || i == 7) ? v != 128 : 1;
            assert(rm_hid_report_size(one, 9) == (valid2 ? 8u : 0u));
            assert(rm_hid_report_size_ex(one, 9, 1) == (valid4 ? 8u : 0u));

            one[0] = 5;
            valid4 = i == 1 ? v <= 0x7f : v == 0;
            assert(rm_hid_report_size(one, 9) == 0u);
            assert(rm_hid_report_size_ex(one, 9, 1) == (valid4 ? 2u : 0u));

            if (i > 1)
                one[1] = 0;
            assert(rm_hid_neutral_report(one, 9) == (v == 0));
        }
        for (size_t i = 3; key_v4 && i < 9; ++i) {
            for (size_t j = i + 1; j < 9; ++j) {
                unsigned char duplicate[9] = {2};
                duplicate[i] = duplicate[j] = (unsigned char)v;
                assert(!rm_hid_report_size_ex(duplicate, 9, 1));
            }
        }
    }
}

static void nkro(void)
{
    unsigned char report[RM_HID_NKRO_INPUT_SIZE] = {RM_HID_KEYBOARD_ID};
    assert(rm_hid_nkro_report_size(report, sizeof(report)) == RM_HID_KEYBOARD_REPORT_SIZE);
    assert(rm_hid_neutral_report(report, sizeof(report)) == 1);
    assert(!rm_hid_nkro_report_size(report, sizeof(report) - 1));
    assert(!rm_hid_nkro_report_size(NULL, sizeof(report)));

    /* Test every single bit in the 19-byte bitmap (usages 0x00..0x97). */
    for (unsigned int usage = 0; usage <= RM_HID_NKRO_MAX_USAGE; ++usage) {
        memset(report, 0, sizeof(report));
        report[0] = RM_HID_KEYBOARD_ID;
        report[2 + (usage >> 3)] = (unsigned char)(1u << (usage & 7u));
        int ok = rm_hid_key_usage_v4((unsigned char)usage);
        assert(rm_hid_nkro_report_size(report, sizeof(report)) ==
               (ok ? RM_HID_KEYBOARD_REPORT_SIZE : 0u));
        assert(rm_hid_neutral_report(report, sizeof(report)) == 0);
    }

    /* Full 10-key simultaneous NKRO chord (impossible in 6KRO). */
    memset(report, 0, sizeof(report));
    report[0] = RM_HID_KEYBOARD_ID;
    report[1] = 0x05;
    for (unsigned char u = 0x04; u < 0x0e; ++u)
        report[2 + (u >> 3)] |= (unsigned char)(1u << (u & 7u));
    assert(rm_hid_nkro_report_size(report, sizeof(report)) == RM_HID_KEYBOARD_REPORT_SIZE);

    /* Verify 6KRO -> NKRO expansion. */
    const unsigned char k6[9] = {2, 0x22, 0, 0x04, 0x67, 0x73, 0x85, 0x8b, 0x91};
    unsigned char expanded[RM_HID_NKRO_INPUT_SIZE];
    rm_hid_expand_keyboard_6kro(k6, expanded);
    assert(rm_hid_nkro_report_size(expanded, sizeof(expanded)) == RM_HID_KEYBOARD_REPORT_SIZE);
    assert(expanded[0] == 2 && expanded[1] == 0x22);
    for (unsigned int u = 0; u <= RM_HID_NKRO_MAX_USAGE; ++u) {
        int set = (expanded[2 + (u >> 3)] & (1u << (u & 7u))) != 0;
        int want = u == 0x04 || u == 0x67 || u == 0x73 || u == 0x85 || u == 0x8b || u == 0x91;
        assert(set == want);
    }
}

static void releases(void)
{
    RM_HID_RELEASES pending = {0};
    const unsigned char down[9] = {1, 3, 1, 2, 3, 4};
    unsigned char drag[9] = {1, 3, 255, 127, 255, 127};
    const unsigned char idle9[9] = {0};
    const unsigned char idle21[21] = {0};
    const unsigned char mouse_up[9] = {3};
    const unsigned char relative_up[9] = {4};
    const unsigned char keys_up21[21] = {2};
    const unsigned char consumer_up[9] = {5};
    const unsigned char shift[9] = {2, 2};
    const unsigned char nkro_a[21] = {2, 0, 0x10};
    const unsigned char vol_up[9] = {5, RM_HID_CONSUMER_VOL_UP};

    rm_hid_record_success(&pending, shift);
    assert(!pending.mouse[0] && memcmp(pending.keyboard, keys_up21, 21) == 0);
    rm_hid_record_success_len(&pending, keys_up21, 21);
    assert(memcmp(pending.keyboard, idle21, 21) == 0);

    rm_hid_record_success_len(&pending, nkro_a, 21);
    assert(memcmp(pending.keyboard, keys_up21, 21) == 0);
    rm_hid_record_success(&pending, vol_up);
    assert(memcmp(pending.consumer, consumer_up, 9) == 0);

    /* Even a stale absolute release buffer must lose its point and wheels. */
    memcpy(pending.mouse, down, 9);
    rm_hid_record_success(&pending, down);
    assert(memcmp(pending.mouse, mouse_up, 9) == 0);
    assert(rm_hid_report_size(drag, 9) == 7);
    rm_hid_record_success(&pending, drag);
    assert(memcmp(pending.mouse, mouse_up, 9) == 0);

    rm_hid_record_success(&pending, consumer_up);
    assert(memcmp(pending.consumer, idle9, 9) == 0);
    rm_hid_record_success_len(&pending, keys_up21, 21);
    assert(pending.mouse[0] && !pending.keyboard[0]);

    /* IDs 1/3 share the absolute button state. ID 4 has its own. */
    for (unsigned char mask = 0; mask <= 31; ++mask) {
        const unsigned char buttons[9] = {3, mask, 0, 0, 0, 0, 1, 2};
        const unsigned char relative[9] = {4, mask, 1, 128, 255, 127, 129, 127};
        const unsigned char *expected = mask ? mouse_up : idle9;
        drag[1] = mask;
        rm_hid_record_success(&pending, drag);
        assert(memcmp(pending.mouse, expected, 9) == 0);
        rm_hid_record_success(&pending, mouse_up);
        assert(memcmp(pending.mouse, idle9, 9) == 0);
        rm_hid_record_success(&pending, buttons);
        assert(memcmp(pending.mouse, expected, 9) == 0);
        drag[1] = 0;
        rm_hid_record_success(&pending, drag);
        assert(memcmp(pending.mouse, idle9, 9) == 0);
        rm_hid_record_success(&pending, relative);
        assert(memcmp(pending.mouse, mask ? relative_up : idle9, 9) == 0);
        rm_hid_record_success(&pending, relative_up);
        assert(memcmp(pending.mouse, idle9, 9) == 0);
    }
}

int main(void)
{
    descriptor();
    validation();
    nkro();
    releases();
    printf("PASS remoteman-hid v4, %zu descriptor bytes, abs IDs 1(7)/3(8), "
           "NKRO kbd ID 2(21), rel ID 4(8), consumer ID 5(2)\n",
           sizeof(RmHidReportDescriptor));
    return 0;
}
