/* Offline acceptance: cc -std=c11 -Wall -Wextra -Werror tests/lease.c -o "$OUT/lease" */
#ifdef NDEBUG
#undef NDEBUG
#endif
#include <assert.h>
#include <stdio.h>

#include "../lease.h"

static const unsigned char v2[] = "RMH2";
static const unsigned char v3[] = "RMH3";
static const unsigned char v4[] = "RMH4";
static const unsigned char shift[9] = {2, 2};
static const unsigned char nkro_chord[21] = {2, 0x02, 0xf0, 0x0f}; /* Shift + 8 keys */
static const unsigned char nkro_up[21] = {2};
static const unsigned char drag[9] = {1, 1, 91, 23, 45, 67};
static const unsigned char mouse_up[9] = {3};
static const unsigned char relative_drag[9] = {4, 31, 1, 128, 255, 127, 129};
static const unsigned char relative_pan[9] = {4, 0, 0, 0, 0, 0, 0, 1};
static const unsigned char relative_up[9] = {4};
static const unsigned char keys_up[9] = {2};
static const unsigned char consumer_mute[9] = {5, RM_HID_CONSUMER_MUTE};
static const unsigned char consumer_up[9] = {5};
static const uint64_t span = 20000000; /* Two seconds in interrupt time. */

typedef struct {
    unsigned int fail;
    unsigned int count;
    unsigned char ids[3];
} TRACE;

static int release(void *context, unsigned char *report, size_t length)
{
    TRACE *trace = context;
    assert(trace->count < 3);
    assert(report[0] == 3 || report[0] == 4 || report[0] == 2 || report[0] == 5);
    if (report[0] == 2) {
        assert(length == RM_HID_NKRO_INPUT_SIZE);
        assert(rm_hid_nkro_report_size(report, length) == RM_HID_KEYBOARD_REPORT_SIZE);
    } else {
        assert(length == RM_HID_INPUT_SIZE);
        assert(rm_hid_report_size_ex(report, length, 1) == (report[0] == 5 ? 2u : 8u));
    }
    for (size_t i = 1; i < length; ++i)
        assert(report[i] == 0);
    trace->ids[trace->count++] = report[0];
    unsigned int bit = report[0] == 2 ? 2u : report[0] == 5 ? 4u : 1u;
    return !(trace->fail & bit);
}

static void begin(RM_HID_LEASE *lease, const unsigned char *magic)
{
    rm_hid_lease_open(lease);
    assert(!rm_hid_lease_report_size(lease, relative_drag, 9));
    assert(!rm_hid_lease_nkro_size(lease, nkro_chord, 21));
    assert(!rm_hid_lease_renew(lease, NULL, 0));
    assert(!rm_hid_lease_renew(lease, shift, 0));
    assert(!rm_hid_lease_held(lease));
    assert(!rm_hid_lease_remaining(lease, 0));
    assert(rm_hid_lease_begin(lease, magic, 4));
}

static void accept_report(RM_HID_LEASE *lease, const unsigned char *report, uint64_t now)
{
    unsigned int expected = report[0] == 1 ? 7u : report[0] == 2 ? 9u : report[0] == 5 ? 2u : 8u;
    assert(rm_hid_lease_report_size(lease, report, 9) == expected);
    assert(rm_hid_lease_renew(lease, report, now));
}

static void accept_nkro(RM_HID_LEASE *lease, const unsigned char *report, uint64_t now)
{
    assert(rm_hid_lease_nkro_size(lease, report, 21) == RM_HID_KEYBOARD_REPORT_SIZE);
    assert(rm_hid_lease_renew_len(lease, report, 21, now));
}

static void handshake(void)
{
    RM_HID_LEASE lease = {0};
    const unsigned char old[] = "RMH1";
    const unsigned char bad[] = "RMX4";
    assert(!rm_hid_lease_begin(&lease, v4, 4));
    rm_hid_lease_open(&lease);
    assert(!rm_hid_lease_begin(&lease, NULL, 4));
    assert(!rm_hid_lease_begin(&lease, old, 4));
    assert(!rm_hid_lease_begin(&lease, bad, 4));
    assert(!rm_hid_lease_begin(&lease, v4, 3));
    assert(!rm_hid_lease_begin(&lease, v4, 5));
    assert(!rm_hid_lease_renew(&lease, NULL, 9));

    /* v2 rejects relative, AC Pan, consumer and NKRO. */
    assert(rm_hid_lease_begin(&lease, v2, 4));
    accept_report(&lease, shift, 0);
    assert(!rm_hid_lease_begin(&lease, v3, 4));
    assert(!rm_hid_lease_report_size(&lease, relative_drag, 9));
    assert(!rm_hid_lease_report_size(&lease, consumer_mute, 9));
    assert(!rm_hid_lease_nkro_size(&lease, nkro_chord, 21));
    assert(rm_hid_lease_remaining(&lease, span - 1) == 1);
    assert(rm_hid_lease_expired(&lease, span));
    assert(!rm_hid_lease_renew(&lease, NULL, span));
    TRACE trace = {0};
    assert(rm_hid_lease_end(&lease, release, &trace));
    assert(trace.count == 1 && trace.ids[0] == 2);

    /* v3 allows relative, still rejects AC Pan, consumer and NKRO. */
    begin(&lease, v3);
    assert(rm_hid_lease_report_size(&lease, relative_drag, 9) == 8);
    assert(!rm_hid_lease_report_size(&lease, relative_pan, 9));
    assert(!rm_hid_lease_report_size(&lease, consumer_mute, 9));
    assert(!rm_hid_lease_nkro_size(&lease, nkro_chord, 21));
    accept_report(&lease, relative_up, 1);
    assert(rm_hid_lease_end(&lease, release, &trace));

    /* v4 enables AC Pan, consumer and NKRO; subsequent v2 must not inherit v4. */
    begin(&lease, v4);
    assert(rm_hid_lease_report_size(&lease, relative_pan, 9) == 8);
    assert(rm_hid_lease_report_size(&lease, consumer_mute, 9) == 2);
    assert(rm_hid_lease_nkro_size(&lease, nkro_chord, 21) == 21);
    assert(rm_hid_lease_end(&lease, release, &trace));

    begin(&lease, v2);
    assert(!rm_hid_lease_report_size(&lease, relative_drag, 9));
    assert(!rm_hid_lease_report_size(&lease, consumer_mute, 9));
    assert(!rm_hid_lease_nkro_size(&lease, nkro_chord, 21));
    assert(rm_hid_lease_end(&lease, release, &trace));
}

static void renewals(void)
{
    RM_HID_LEASE lease;
    begin(&lease, v2);
    assert(!rm_hid_lease_expired(&lease, 10 * span));
    assert(rm_hid_lease_renew(&lease, NULL, 10 * span));
    assert(!rm_hid_lease_held(&lease));
    uint64_t start = 20 * span;
    assert(rm_hid_lease_renew(&lease, shift, start));
    assert(!rm_hid_lease_expired(&lease, start + span - 1));
    assert(rm_hid_lease_renew(&lease, NULL, start + span - 1));
    assert(rm_hid_lease_remaining(&lease, start + span) == span - 1);
    assert(rm_hid_lease_renew(&lease, drag, start + 2 * span - 2));
    assert(rm_hid_lease_remaining(&lease, start + 2 * span) == span - 2);
    assert(rm_hid_lease_renew(&lease, mouse_up, start + 3 * span - 3));
    assert(!lease.pending.mouse[0] && lease.pending.keyboard[0]);
    assert(rm_hid_lease_renew(&lease, keys_up, start + 4 * span - 4));
    assert(!rm_hid_lease_held(&lease));
    assert(!rm_hid_lease_expired(&lease, start + 50 * span));
    assert(rm_hid_lease_renew(&lease, drag, start + 51 * span));
    assert(!rm_hid_lease_renew(&lease, NULL, start + 52 * span + 1));
    TRACE trace = {0};
    assert(rm_hid_lease_end(&lease, release, &trace));
    assert(trace.count == 1 && trace.ids[0] == 3);
}

static void release_and_reopen(const unsigned char *magic, const unsigned char *press,
                               unsigned char release_id)
{
    for (unsigned int fail = 0; fail < 4; ++fail) {
        RM_HID_LEASE lease;
        TRACE trace = {0};
        trace.fail = fail;
        begin(&lease, magic);
        accept_report(&lease, shift, 10);
        accept_report(&lease, press, 11);
        assert(rm_hid_lease_end(&lease, release, &trace) == (fail == 0));
        assert(trace.count == 2 && trace.ids[0] == release_id && trace.ids[1] == 2);
        assert(!rm_hid_lease_held(&lease));
        assert(!rm_hid_lease_renew(&lease, NULL, 12));
        assert(!rm_hid_lease_begin(&lease, magic, 4));
        assert(rm_hid_lease_end(&lease, release, &trace));
        assert(trace.count == 2);

        if (!fail) {
            begin(&lease, magic);
            assert(rm_hid_lease_renew(&lease, shift, 100));
            assert(rm_hid_lease_remaining(&lease, 11 + span) == 89);
            assert(rm_hid_lease_expired(&lease, 100 + span));
        }
    }
}

static void v4_nkro_and_consumer_release(void)
{
    for (unsigned int fail = 0; fail < 8; ++fail) {
        RM_HID_LEASE lease;
        TRACE trace = {0};
        trace.fail = fail;
        begin(&lease, v4);
        accept_nkro(&lease, nkro_chord, 10);
        accept_report(&lease, relative_drag, 11);
        accept_report(&lease, consumer_mute, 12);
        assert(rm_hid_lease_held(&lease));

        /* Malformed report triggers release_only across all three devices. */
        rm_hid_lease_rejected(&lease);
        assert(!rm_hid_lease_nkro_size(&lease, nkro_chord, 21));
        assert(!rm_hid_lease_report_size(&lease, relative_pan, 9));
        assert(!rm_hid_lease_report_size(&lease, consumer_mute, 9));
        assert(rm_hid_lease_nkro_size(&lease, nkro_up, 21) == 21);
        assert(rm_hid_lease_report_size(&lease, consumer_up, 9) == 2);

        /* Timeout/close must release mouse first, then keyboard, then consumer. */
        assert(rm_hid_lease_end(&lease, release, &trace) == (fail == 0));
        assert(trace.count == 3 && trace.ids[0] == 4 && trace.ids[1] == 2 && trace.ids[2] == 5);
    }

    /* Clean recovery using NKRO neutral + consumer neutral. */
    RM_HID_LEASE lease;
    begin(&lease, v4);
    accept_nkro(&lease, nkro_chord, 10);
    accept_report(&lease, consumer_mute, 11);
    rm_hid_lease_rejected(&lease);
    accept_nkro(&lease, nkro_up, 12);
    assert(lease.release_only && rm_hid_lease_held(&lease));
    accept_report(&lease, consumer_up, 13);
    assert(!lease.release_only && !rm_hid_lease_held(&lease));
}

static void acceptance_at_deadline(void)
{
    RM_HID_LEASE lease;
    TRACE trace = {0};
    uint64_t start = UINT64_MAX - span / 2;
    begin(&lease, v2);
    assert(rm_hid_lease_renew(&lease, shift, start));
    assert(rm_hid_lease_remaining(&lease, start + span - 1) == 1);
    assert(rm_hid_lease_expired(&lease, start + span));
    assert(!rm_hid_lease_renew(&lease, drag, start + span));
    assert(rm_hid_lease_end(&lease, release, &trace));
    assert(trace.count == 2 && trace.ids[0] == 3 && trace.ids[1] == 2);

    begin(&lease, v2);
    assert(rm_hid_lease_renew(&lease, shift, 1));
    assert(!rm_hid_lease_renew(&lease, keys_up, 1 + span));
    assert(!rm_hid_lease_renew(&lease, NULL, 2 + span));
    assert(rm_hid_lease_end(&lease, release, &trace));
    assert(trace.count == 2);
}

static void rejected_release_cannot_extend_hold(void)
{
    RM_HID_LEASE lease;
    TRACE trace = {0};
    const unsigned char scroll[9] = {3, 0, 0, 0, 0, 0, 1};
    const unsigned char pan[9] = {3, 0, 0, 0, 0, 0, 0, 1};
    begin(&lease, v4);
    rm_hid_lease_rejected(&lease);
    assert(!lease.release_only);
    assert(rm_hid_lease_renew(&lease, shift, 1));
    assert(rm_hid_lease_renew(&lease, drag, 2));
    rm_hid_lease_rejected(&lease);
    assert(lease.release_only);
    assert(!rm_hid_neutral_report(NULL, 0));
    assert(!rm_hid_neutral_report(scroll, 9));
    assert(!rm_hid_neutral_report(pan, 9));
    assert(!rm_hid_neutral_report(drag, 9));
    assert(!rm_hid_neutral_report(shift, 9));
    assert(rm_hid_neutral_report(mouse_up, 9));
    assert(rm_hid_neutral_report(keys_up, 9));
    assert(rm_hid_neutral_report(nkro_up, 21));
    assert(rm_hid_neutral_report(consumer_up, 9));
    assert(rm_hid_lease_renew(&lease, mouse_up, span));
    assert(lease.release_only && rm_hid_lease_remaining(&lease, span) == 2);
    assert(rm_hid_lease_renew(&lease, keys_up, span + 1));
    assert(!lease.release_only && !rm_hid_lease_held(&lease));
    assert(rm_hid_lease_renew(&lease, drag, span + 2));
    rm_hid_lease_rejected(&lease);
    assert(rm_hid_lease_expired(&lease, 2 * span + 2));
    assert(rm_hid_lease_end(&lease, release, &trace));
    assert(trace.count == 1 && trace.ids[0] == 3);
}

static void switch_mice(void)
{
    const unsigned char *const down[] = {drag, relative_drag};
    const unsigned char *const up[] = {mouse_up, relative_up};
    const unsigned char motion[][9] = {{1, 0, 3, 1, 4, 2}, {4, 0, 255, 255, 1, 0, 127}};
    const unsigned char buttons[9] = {3, 2};
    const unsigned char wheel[9] = {4, 0, 0, 0, 0, 0, 1};

    for (unsigned int owner = 0; owner < 2; ++owner) {
        const unsigned int other = 1 - owner;
        RM_HID_LEASE lease;
        TRACE trace = {0};
        begin(&lease, v3);
        accept_report(&lease, down[owner], 1);
        accept_report(&lease, motion[other], 2);
        accept_report(&lease, up[other], 3);
        assert(lease.pending.mouse[0] == up[owner][0]);

        assert(!rm_hid_lease_report_size(&lease, down[other], 9));
        if (owner == 1)
            assert(!rm_hid_lease_report_size(&lease, buttons, 9));
        rm_hid_lease_rejected(&lease);
        assert(!rm_hid_lease_report_size(&lease, up[other], 9));
        assert(!rm_hid_lease_report_size(&lease, motion[owner], 9));
        assert(!rm_hid_lease_report_size(&lease, wheel, 9));
        assert(lease.release_only && rm_hid_lease_remaining(&lease, span) == 3);
        accept_report(&lease, up[owner], span);
        assert(!lease.release_only && !rm_hid_lease_held(&lease));

        accept_report(&lease, shift, span + 1);
        accept_report(&lease, down[owner], span + 1);
        accept_report(&lease, up[owner], span + 1);
        assert(!lease.pending.mouse[0] && lease.pending.keyboard[0]);
        accept_report(&lease, down[other], span + 2);
        accept_report(&lease, motion[owner], span + 3);
        assert(!rm_hid_lease_renew(&lease, NULL, 2 * span + 3));
        assert(rm_hid_lease_end(&lease, release, &trace));
        assert(trace.count == 2 && trace.ids[0] == up[other][0] && trace.ids[1] == 2);
    }

    RM_HID_LEASE lease;
    TRACE trace = {0};
    begin(&lease, v3);
    accept_report(&lease, relative_drag, 1);
    assert(!rm_hid_lease_renew(&lease, motion[1], 1 + span));
    assert(rm_hid_lease_end(&lease, release, &trace));
    assert(trace.count == 0);
}

int main(void)
{
    assert(RM_HID_LEASE_MS == 2000 && RM_HID_LEASE_TICKS == span);
    handshake();
    renewals();
    release_and_reopen(v2, drag, 3);
    release_and_reopen(v3, relative_drag, 4);
    release_and_reopen(v4, relative_drag, 4);
    v4_nkro_and_consumer_release();
    acceptance_at_deadline();
    rejected_release_cannot_extend_hold();
    switch_mice();
    puts("PASS remoteman-hid: RMH2/RMH3/RMH4, NKRO, consumer, AC Pan, ownership, deadlines and releases");
    return 0;
}
