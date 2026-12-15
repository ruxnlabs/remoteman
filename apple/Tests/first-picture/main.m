// Run on a Mac with Metal. Pass a self-contained HEVC Main10 4:2:0 keyframe (640 x 360).
// From the repo root, set live to the built viewer's Contents/Frameworks directory:
// xcrun clang -fobjc-arc -framework AppKit -Icrates/remoteman-core/include -L"$live" \
//   -Wl,-rpath,"$live" -lRemotemanLive apple/Tests/first-picture/main.m -o /tmp/test-first-picture
// /tmp/test-first-picture frame420.hevc [--window]
// /tmp/test-first-picture wide3440x1440.hevc --wide [wide444.hevc]
// Supply the second 3440 x 1440 10-bit HEVC keyframe to test a live 4:4:4 → 4:2:0 → 4:4:4 switch.
#import <AppKit/AppKit.h>
#include <stdatomic.h>
#include "remoteman_core.h"

void rm_library_init(const char *);
char *rm_machines_command(const char *), *rm_machines_read(void);
char *rm_settings_computer_write(const char *, const char *, const char *);
char *rm_settings_write(const char *, const char *);
char *rm_live_start(void *, const char *, const char *), *rm_live_status(void *);
bool rm_live_can_retry_mirror(void *);
void rm_live_end(void *);

static void check(bool valid, NSString *message) {
    if (!valid) { fprintf(stderr, "%s\n", message.UTF8String); exit(1); }
}
static void success(char *error) {
    if (error) { fprintf(stderr, "%s\n", error); free(error); exit(1); }
}
static NSDictionary *readJSON(char *str) {
    if (!str) return nil;
    NSData *data = [NSData dataWithBytes:str length:strlen(str)];
    free(str);
    return [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
}

enum Reply { DriverTimeout, OtherFailure, Accept };
static _Atomic(enum Reply) reply;
static atomic_int placement;
static bool ultraWide;
static bool testGaming;
static atomic_int requestedChroma, requestedRate, displayChanges;
static int streamChroma;
static char initialDecoders[128];
static atomic_int configurations, presses, releases, pointerY;
static atomic_bool dragged;
static void displayMessage(void *ctx, const char *json) {
    if (strstr(json, "\"configure\"")) {
        printf("Display request %s\n", json);
        if (testGaming) @autoreleasepool {
            NSDictionary *message = readJSON(strdup(json));
            if (message[@"display"]) atomic_fetch_add(&displayChanges, 1);
            if (message[@"bitrate"]) atomic_store(&requestedRate, [message[@"bitrate"] intValue]);
            if (message[@"decoders"]) {
                NSMutableArray *names = [NSMutableArray array];
                for (NSDictionary *mode in message[@"decoders"]) {
                    NSString *name = mode[@"codec"];
                    int chroma = [mode[@"chroma"] intValue];
                    check([mode[@"depth"] intValue] == 10 && (chroma == 420 || chroma == 444),
                          @"Invalid decoder request");
                    [names addObject:chroma == 444 ? [name stringByAppendingString:@"444"] : name];
                }
                check(names.count && [names containsObject:@"hevc"], @"Missing HEVC 4:2:0 decoder");
                if ([names containsObject:@"hevc444"]) {
                    check([[names componentsJoinedByString:@","] isEqual:@(initialDecoders)],
                          @"Did not restore original decoder preference");
                    atomic_store(&requestedChroma, 444);
                } else {
                    atomic_store(&requestedChroma, 420);
                }
            }
        }
        atomic_fetch_add(&configurations, 1);
    }
}
static void pointer(void *ctx, const rm_input *event) {
    if (event->kind == 1) {
        atomic_store(&pointerY, (int)(event->y * 1000));
        if (atomic_load(&presses) > atomic_load(&releases) && event->y > .08f) {
            atomic_store(&dragged, true);
        }
    }
    if (event->kind == 3 && event->button == 0) {
        printf("Left button %s at y=%d/1000\n", event->down ? "down" : "up", atomic_load(&pointerY));
        atomic_fetch_add(event->down ? &presses : &releases, 1);
    }
}
static int32_t answer(void *ctx, const rm_client_info *client, rm_accept *a) {
    atomic_store(&placement, client->placement);
    switch (atomic_load(&reply)) {
    case DriverTimeout:
        snprintf(a->refuse, sizeof a->refuse, "the driver's frame channel didn't appear in 6 s: no frame was shown on its monitor");
        return 0;
    case OtherFailure:
        snprintf(a->refuse, sizeof a->refuse, "could not start the encoder");
        return 0;
    case Accept:
        a->depth = 10; a->width = ultraWide ? 3440 : 640; a->height = ultraWide ? 1440 : 360; a->refresh = 30; a->chroma = 420;
        if (testGaming) {
            snprintf(initialDecoders, sizeof initialDecoders, "%s", client->decoders);
            check(strstr(initialDecoders, "hevc444") != NULL, @"4:4:4 not offered at startup");
            a->chroma = 444;
        }
        return 1;
    }
}

static void awaitStatus(void *handle, NSString *phase, bool retry, NSTimeInterval timeout, void (^tick)(void)) {
    NSTimeInterval until = NSProcessInfo.processInfo.systemUptime + timeout;
    NSDictionary *s;
    do {
        if (tick) tick();
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.03]];
        s = readJSON(rm_live_status(handle));
        if ([s[@"phase"] isEqual:phase] && [s[@"canRetryMirror"] boolValue] == retry && rm_live_can_retry_mirror(handle) == retry) return;
    } while (NSProcessInfo.processInfo.systemUptime < until);
    check(false, [NSString stringWithFormat:@"Expected %@ mirror=%d, got %@", phase, retry, s]);
}

// Let the isolated viewer receive input without activating it over the user's app.
@interface TestApplication : NSApplication
@end
@implementation TestApplication
- (BOOL)isActive { return YES; }
@end

@interface TestWindow : NSWindow
@end
@implementation TestWindow
- (NSRect)constrainFrameRect:(NSRect)frame toScreen:(NSScreen *)screen {
    // The simulated full-screen frame includes the menu bar and Dock.
    if (ultraWide && NSEqualSizes(frame.size, NSMakeSize(3440, 1440))) return frame;
    return [super constrainFrameRect:frame toScreen:screen];
}
@end

static void gesture(NSWindow *window, NSPoint start, NSPoint delta) {
    NSEventType sequence[] = { NSEventTypeLeftMouseDown, NSEventTypeLeftMouseDragged, NSEventTypeLeftMouseDragged, NSEventTypeLeftMouseUp };
    for (int i = 0; i < 4; i++) {
        if ((i == 1 || i == 2) && NSEqualPoints(delta, NSZeroPoint)) continue;
        NSPoint p = NSMakePoint(start.x + delta.x * MIN(i, 2) / 2, start.y + delta.y * MIN(i, 2) / 2);
        [window sendEvent:[NSEvent mouseEventWithType:sequence[i] location:p modifierFlags:0
                  timestamp:NSProcessInfo.processInfo.systemUptime windowNumber:window.windowNumber
                  context:nil eventNumber:i clickCount:1 pressure:1]];
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.03]];
    }
}

static void checkStatistics(NSWindow *window, void *handle, void (^pump)(double)) {
    NSView *clip = window.contentView.subviews.lastObject;
    NSView *card = nil;
    for (NSView *child in clip.subviews) {
        if ([NSStringFromClass(child.class) hasSuffix:@".ConnectionCard"]) card = child;
    }
    check(card && !card.hidden, @"Statistics missing at startup");
    printf("Statistics %s, toolbar %s\n", NSStringFromRect(card.frame).UTF8String,
           NSStringFromRect(clip.subviews.lastObject.frame).UTF8String);
    check(NSContainsRect(clip.bounds, card.frame) && !NSIntersectsRect(card.frame, clip.subviews.lastObject.frame),
          @"Statistics clipped or overlap toolbar");
    NSRect initial = card.frame;
    NSPoint latency = NSMakePoint(NSMaxX(initial) - 70, NSMaxY(initial) - 60);
    gesture(window, latency, NSZeroPoint);
    pump(.7);
    gesture(window, latency, NSZeroPoint);
    pump(.2);
    check(!card.hidden && NSEqualRects(initial, card.frame), @"Latency toggle moved or hid the card");
    // Resetting the average stays local.
    NSPoint reset = NSMakePoint(NSMaxX(initial) - 36, NSMinY(initial) + 56);
    gesture(window, reset, NSZeroPoint);
    pump(.1);
    check(!card.hidden && NSEqualRects(initial, card.frame), @"Click reset moved or hid the card");
    gesture(window, NSMakePoint(NSMidX(initial), NSMidY(initial)), NSMakePoint(90, -70));
    pump(.2);
    printf("After drag %s\n", NSStringFromRect(card.frame).UTF8String);
    gesture(window, NSMakePoint(NSMaxX(card.frame) - 28, NSMaxY(card.frame) - 22), NSZeroPoint);
    pump(.2);
    check(card.hidden, @"Statistics stayed visible");
    // English toolbar with the fixed name field and a 960-point test window.
    NSRect bar = clip.subviews.lastObject.frame;
    if (testGaming) {
        int changes = atomic_load(&displayChanges);
        int previousRate = atomic_load(&requestedRate);
        NSString *before = readJSON(rm_live_status(handle))[@"message"];
        check([before containsString:@"4:4:4"], @"Expected 4:4:4 before gaming mode");
        NSPoint controller = NSMakePoint(NSMinX(bar) + 548, NSMidY(bar));
        gesture(window, controller, NSZeroPoint);
        pump(1);
        check(streamChroma == 420 && atomic_load(&requestedRate) == 80000000,
              @"Gaming mode did not request 4:2:0 and 80 Mbit/s");
        NSString *during = readJSON(rm_live_status(handle))[@"message"];
        check([during containsString:@"4:2:0"], @"Viewer did not switch to 4:2:0");
        check(card.hidden && changes == atomic_load(&displayChanges), @"Gaming mode changed display or opened Stats");
        gesture(window, controller, NSZeroPoint);
        pump(1);
        check(streamChroma == 444 && atomic_load(&requestedRate) == previousRate,
              @"Gaming mode did not restore the original stream and rate");
        NSString *after = readJSON(rm_live_status(handle))[@"message"];
        check([after containsString:@"4:4:4"], @"Viewer did not return to 4:4:4");
        printf("Video before, during and after: %s / %s / %s\n", before.UTF8String, during.UTF8String, after.UTF8String);
        check(card.hidden && changes == atomic_load(&displayChanges), @"Restoring picture changed display or opened Stats");
        puts("PASS: gaming mode and restore without display changes");
    }
    gesture(window, NSMakePoint(NSMinX(bar) + 588, NSMidY(bar)), NSZeroPoint);
    pump(.2);
    check(!card.hidden, @"Chart button did not restore statistics");
    check(!NSEqualRects(initial, card.frame), @"Statistics did not move");
    check(atomic_load(&presses) == 1 && atomic_load(&releases) == 1, @"Statistics sent a remote click");
}

static void checkWindow(NSWindow *window, void *handle, void (^sendFrame)(void)) {
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    window.alphaValue = 0;
    [window makeKeyAndOrderFront:nil];
    awaitStatus(handle, @"streaming", false, 10, sendFrame);
    void (^pump)(double) = ^(double seconds) {
        NSTimeInterval end = NSProcessInfo.processInfo.systemUptime + seconds;
        do {
            awaitStatus(handle, @"streaming", false, 1, sendFrame);
        } while (NSProcessInfo.processInfo.systemUptime < end);
    };
    // Replay the resize notifications with a full-size content view, without changing Spaces.
    NSRect small = ultraWide ? NSMakeRect(100, 100, 1100, 720) : NSMakeRect(100, 100, 800, 450);
    NSRect large = ultraWide ? NSMakeRect(0, 0, 3440, 1440) : NSMakeRect(100, 100, 1280, 720);
    if (ultraWide) window.contentMinSize = NSMakeSize(720, 520);
    [window setFrame:large display:NO];
    [center postNotificationName:NSWindowDidEnterFullScreenNotification object:window];
    pump(.25);
    int before = atomic_load(&configurations);
    check(before > 0, @"Full screen did not resize the desktop");
    [center postNotificationName:NSWindowWillExitFullScreenNotification object:window];
    [window setFrame:small display:NO];
    [center postNotificationName:NSWindowDidExitFullScreenNotification object:window];
    pump(1.3);
    printf("Display requests before/after exit %d/%d\n", before, atomic_load(&configurations));
    NSRect fitted = window.frame;
    NSSize content = window.contentView.bounds.size;
    printf("Restored %.0fx%.0f, fitted %.0fx%.0f\n", small.size.width, small.size.height, content.width, content.height);
    check(fabs(content.width - content.height * large.size.width / large.size.height) <= 1,
          @"Restored window leaves bars around the desktop");
    check(content.height >= window.contentMinSize.height && content.width >= window.contentMinSize.width,
          @"Fit ignored the viewer's minimum size");
    NSPoint start = NSMakePoint(120, window.contentView.bounds.size.height - 12);
    NSView *hit = [window.contentView.superview hitTest:start];
    printf("Hit 12 pt below top: %s, moves Mac window %d\n", NSStringFromClass(hit.class).UTF8String, hit.mouseDownCanMoveWindow);
    NSEventType sequence[] = { NSEventTypeLeftMouseDown, NSEventTypeLeftMouseDragged, NSEventTypeLeftMouseUp };
    for (int i = 0; i < 3; i++) {
        NSPoint point = NSMakePoint(start.x, start.y - i * 40);
        [window sendEvent:[NSEvent mouseEventWithType:sequence[i] location:point modifierFlags:0
                  timestamp:NSProcessInfo.processInfo.systemUptime windowNumber:window.windowNumber
                  context:nil eventNumber:i clickCount:1 pressure:1]];
    }
    pump(.3);
    printf("Left button presses/releases %d/%d\n", atomic_load(&presses), atomic_load(&releases));
    check(atomic_load(&presses) == 1 && atomic_load(&releases) == 1 && atomic_load(&dragged), @"Remote drag was lost");
    check(NSEqualRects(fitted, window.frame) && !hit.mouseDownCanMoveWindow, @"Picture can move the Mac window");
    check(atomic_load(&configurations) == before, @"Exiting full screen shrank the desktop");
    [window setFrame:large display:NO];
    [center postNotificationName:NSWindowDidEnterFullScreenNotification object:window];
    pump(.2);
    check(atomic_load(&configurations) == before, @"Returning to full screen resized the desktop");
    [center postNotificationName:NSWindowWillExitFullScreenNotification object:window];
    [window setFrame:small display:NO];
    [center postNotificationName:NSWindowDidExitFullScreenNotification object:window];
    [window setFrame:NSMakeRect(100, 100, 960, 540) display:NO];
    pump(.3);
    check(atomic_load(&configurations) == before, @"Resized before the window settled");
    pump(1.1);
    check(atomic_load(&configurations) == before + 1, @"Manual resizing did not resume");
    if (ultraWide) checkStatistics(window, handle, pump);
}

int main(int argc, char **argv) {
    @autoreleasepool {
        ultraWide = (argc == 3 || argc == 4) && !strcmp(argv[2], "--wide");
        testGaming = ultraWide && argc == 4;
        NSData *frame444 = testGaming ? [NSData dataWithContentsOfFile:@(argv[3])] : nil;
        check(!testGaming || frame444.length, @"Missing HEVC 4:4:4 frame");
        streamChroma = testGaming ? 444 : 420;
        atomic_store(&requestedChroma, streamChroma);
        bool testWindow = ultraWide || (argc == 3 && !strcmp(argv[2], "--window"));
        check(argc == 2 || testWindow, @"Expected path to HEVC 4:2:0 keyframe and optionally --window or --wide");
        NSData *frame = [NSData dataWithContentsOfFile:@(argv[1])];
        check(frame.length > 0, @"Could not read the keyframe");
        if (testWindow) [TestApplication sharedApplication];
        else [NSApplication sharedApplication];
        NSString *dir = [NSTemporaryDirectory() stringByAppendingPathComponent:NSUUID.UUID.UUIDString];
        char error[512] = {0}, info[256] = {0};
        const char *features = testWindow ? "video,placement,configure,input" : "video,mirror,placement";
        rm_host_callbacks cb = { .on_client = answer, .on_message = displayMessage, .on_input = pointer };
        rm_host *host = rm_host_start("127.0.0.1:0", [dir stringByAppendingPathComponent:@"host"].fileSystemRepresentation,
                                      "First picture test", "windows", features, 1, cb, error, sizeof error);
        check(host != NULL, @(error));
        rm_host_info(host, info, sizeof info);
        NSString *address = [@(info) componentsSeparatedByString:@"\t"].firstObject;
        NSString *viewer = [dir stringByAppendingPathComponent:@"viewer"];
        check([NSFileManager.defaultManager createDirectoryAtPath:viewer withIntermediateDirectories:YES attributes:nil error:nil],
              @"Could not create isolated viewer directory");
        rm_library_init(viewer.fileSystemRepresentation);
        if (ultraWide) {
            success(rm_settings_write("gpui.language", "en"));
            if (testGaming) success(rm_settings_write("gpui.pictureProfile", "desktop"));
            success(rm_settings_write("windowControls", "titleBar"));
            success(rm_settings_write("showFiguresAtStart", "true"));
        }
        success(rm_machines_command([NSString stringWithFormat:@"{\"do\":\"pair-save\",\"name\":\"Test\",\"address\":\"%@\"}", address].UTF8String));
        NSDictionary *row = [readJSON(rm_machines_read())[@"computers"] firstObject];
        NSString *computer = row[@"id"];
        success(rm_settings_computer_write(computer.UTF8String, "placement", "only"));
        NSWindow *window = [[TestWindow alloc] initWithContentRect:NSMakeRect(0, 0, 640, 360)
                                                       styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
        NSView *view = [[NSView alloc] initWithFrame:window.contentView.bounds];
        [window.contentView addSubview:view];
        void *handle = (__bridge void *)view;
        void (^start)(bool) = ^(bool mirror) {
            atomic_store(&placement, -1);
            success(rm_live_start((__bridge void *)view, computer.UTF8String, mirror ? address.UTF8String : NULL));
        };
        void (^sendFrame)(void) = ^{
            if (testGaming && streamChroma != atomic_load(&requestedChroma)) {
                streamChroma = atomic_load(&requestedChroma);
                rm_accept stream = { .depth = 10, .width = 3440, .height = 1440, .refresh = 30, .chroma = streamChroma };
                check(rm_host_restart(host, &stream), @"Test host failed to change chroma");
                int rate = atomic_load(&requestedRate);
                NSString *status = [NSString stringWithFormat:@"{\"t\":\"status\",\"bitrate\":%d}", rate ?: 300000000];
                check(rm_host_send_message(host, status.UTF8String), @"Failed to confirm bitrate");
            }
            uint64_t now = rm_host_now_us(host);
            // The prerecorded picture has a synthetic two-millisecond encode interval.
            if (ultraWide && now >= 3000) {
                NSData *picture = streamChroma == 444 ? frame444 : frame;
                rm_host_send_frame_timed(host, picture.bytes, picture.length, 1, now - 3000, now - 2500, now - 500);
            } else {
                rm_host_send_frame(host, frame.bytes, frame.length, 1, now);
            }
        };
        if (testWindow) {
            window.styleMask |= NSWindowStyleMaskResizable;
            atomic_store(&reply, Accept);
            start(false);
            checkWindow(window, handle, sendFrame);
            rm_live_end(handle);
            rm_host_stop(host);
            [NSFileManager.defaultManager removeItemAtPath:dir error:nil];
            puts("PASS: session window");
            return 0;
        }
        atomic_store(&reply, DriverTimeout);
        start(false);
        awaitStatus(handle, @"failed", true, 12, nil);
        check(atomic_load(&placement) == 2, @"Initial hello did not request the saved placement");
        rm_live_end(handle);
        start(true);
        awaitStatus(handle, @"failed", false, 12, nil);
        check(atomic_load(&placement) == 3, @"Mirror retry did not send placement=mirror");
        rm_live_end(handle);

        atomic_store(&reply, OtherFailure);
        start(false);
        awaitStatus(handle, @"failed", false, 12, nil);
        check(atomic_load(&placement) == 2, @"A normal retry lost the saved placement");
        rm_live_end(handle);

        rm_host_set_features(host, "video,placement");
        atomic_store(&reply, DriverTimeout);
        start(false);
        awaitStatus(handle, @"failed", false, 12, nil);
        rm_live_end(handle);

        rm_host_set_features(host, features);
        atomic_store(&reply, Accept);
        start(false);
        awaitStatus(handle, @"connecting", true, 20, nil);
        awaitStatus(handle, @"streaming", false, 10, sendFrame);
        rm_live_end(handle);
        start(true);
        awaitStatus(handle, @"streaming", false, 12, sendFrame);
        check(atomic_load(&placement) == 3, @"Mirror session did not send placement=mirror");

        // A failed second VM owns its own retry screen and can close while the first
        // remains connected and receives video. An attempt to duplicate the first VM
        // must leave its existing session intact.
        NSWindow *otherWindow = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 640, 360)
                                                            styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
        NSView *otherView = [[NSView alloc] initWithFrame:otherWindow.contentView.bounds];
        [otherWindow.contentView addSubview:otherView];
        void *other = (__bridge void *)otherView;
        char *duplicate = rm_live_start(other, computer.UTF8String, NULL);
        check(duplicate && !rm_live_status(other), @"A duplicate VM was attached to a second window");
        free(duplicate);
        success(rm_machines_command("{\"do\":\"pair-save\",\"name\":\"Offline\",\"address\":\"127.0.0.1:1\"}"));
        NSString *otherID = nil;
        for (NSDictionary *saved in readJSON(rm_machines_read())[@"computers"]) {
            if ([saved[@"name"] isEqual:@"Offline"]) { otherID = saved[@"id"]; break; }
        }
        check(otherID != nil, @"The second VM was not saved");
        success(rm_live_start(other, otherID.UTF8String, NULL));
        awaitStatus(other, @"failed", false, 20, sendFrame);
        awaitStatus(handle, @"streaming", false, 2, sendFrame);
        rm_live_end(other);
        check(rm_live_status(other) == NULL, @"Closed VM still has a status");
        awaitStatus(handle, @"streaming", false, 2, sendFrame);
        rm_live_end(handle);
        start(false);
        NSTimeInterval until = NSProcessInfo.processInfo.systemUptime + 10;
        while (atomic_load(&placement) == -1 && NSProcessInfo.processInfo.systemUptime < until) {
            [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.03]];
        }
        check(atomic_load(&placement) == 2, @"Expected a connected host awaiting its first picture");
        awaitStatus(handle, @"connecting", false, 2, nil);
        rm_live_end(handle);
        check(rm_live_status(handle) == NULL && !rm_live_can_retry_mirror(handle), @"Cancel retained a session or retry");

        char *changed = rm_live_start((__bridge void *)view, computer.UTF8String, "127.0.0.1:1");
        check(changed != NULL && rm_live_status(handle) == NULL, @"A mirror retry followed a changed computer address");
        free(changed);
        rm_host_stop(host);
        [NSFileManager.defaultManager removeItemAtPath:dir error:nil];
        puts("PASS: virtual-only timeout, mirror failure, saved placement, unrelated failure, missing capability, late first image, mirror image, independent concurrent VM failure and close, cancellation and changed address");
    }
}
