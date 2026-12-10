// Run on a Mac with Metal. Pass a self-contained HEVC Main10 4:2:0 keyframe (640 x 360).
// From the repo root, set live to the built viewer's Contents/Frameworks directory:
// xcrun clang -fobjc-arc -framework AppKit -Icrates/remoteman-core/include -L"$live" \
//   -Wl,-rpath,"$live" -lRemotemanLive apple/Tests/first-picture/main.m -o /tmp/test-first-picture
// /tmp/test-first-picture frame420.hevc
#import <AppKit/AppKit.h>
#include <stdatomic.h>
#include "remoteman_core.h"

void rm_library_init(const char *);
char *rm_machines_command(const char *), *rm_machines_read(void);
char *rm_settings_computer_write(const char *, const char *, const char *);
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
        a->depth = 10; a->width = 640; a->height = 360; a->refresh = 30; a->chroma = 420;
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

int main(int argc, char **argv) {
    @autoreleasepool {
        check(argc == 2, @"Expected path to 640 x 360 HEVC 4:2:0 keyframe");
        NSData *frame = [NSData dataWithContentsOfFile:@(argv[1])];
        check(frame.length > 0, @"Could not read the keyframe");
        [NSApplication sharedApplication];
        NSString *dir = [NSTemporaryDirectory() stringByAppendingPathComponent:NSUUID.UUID.UUIDString];
        char error[512] = {0}, info[256] = {0};
        const char *features = "video,mirror,placement";
        rm_host_callbacks cb = { .on_client = answer };
        rm_host *host = rm_host_start("127.0.0.1:0", [dir stringByAppendingPathComponent:@"host"].fileSystemRepresentation,
                                      "First picture test", "windows", features, 1, cb, error, sizeof error);
        check(host != NULL, @(error));
        rm_host_info(host, info, sizeof info);
        NSString *address = [@(info) componentsSeparatedByString:@"\t"].firstObject;
        rm_library_init([dir stringByAppendingPathComponent:@"viewer"].fileSystemRepresentation);
        success(rm_machines_command([NSString stringWithFormat:@"{\"do\":\"pair-save\",\"name\":\"Test\",\"address\":\"%@\"}", address].UTF8String));
        NSDictionary *row = [readJSON(rm_machines_read())[@"computers"] firstObject];
        NSString *computer = row[@"id"];
        success(rm_settings_computer_write(computer.UTF8String, "placement", "only"));
        NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 640, 360)
                                                       styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
        NSView *view = [[NSView alloc] initWithFrame:window.contentView.bounds];
        [window.contentView addSubview:view];
        void *handle = (__bridge void *)view;
        void (^start)(bool) = ^(bool mirror) {
            atomic_store(&placement, -1);
            success(rm_live_start((__bridge void *)view, computer.UTF8String, mirror ? address.UTF8String : NULL));
        };
        void (^sendFrame)(void) = ^{
            rm_host_send_frame(host, frame.bytes, frame.length, 1, rm_host_now_us(host));
        };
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
