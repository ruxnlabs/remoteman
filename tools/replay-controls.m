// Usage: build with clang -fobjc-arc -dynamiclib -framework Cocoa, then inject only into the local replay.
// Feed AppKit mouse events to this process's own window. No global input or cursor movement.
#import <Cocoa/Cocoa.h>

static void click(NSWindow *w, CGFloat fromRight, CGFloat fromTop) {
    NSView *view = w.contentView;
    NSPoint pos = NSMakePoint(NSWidth(view.bounds) - fromRight,
                              view.isFlipped ? fromTop : NSHeight(view.bounds) - fromTop);
    pos = [view convertPoint:pos toView:nil];
    for (NSNumber *type in @[@(NSEventTypeLeftMouseDown), @(NSEventTypeLeftMouseUp)]) {
        NSEvent *event = [NSEvent mouseEventWithType:type.unsignedIntegerValue
            location:pos modifierFlags:0 timestamp:NSProcessInfo.processInfo.systemUptime
            windowNumber:w.windowNumber context:nil eventNumber:1 clickCount:1 pressure:1.0];
        [NSApp sendEvent:event];
    }
}
static void after(double s, dispatch_block_t block) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(s * NSEC_PER_SEC)), dispatch_get_main_queue(), block);
}
__attribute__((constructor))
static void verifyControls(void) {
    after(1.0, ^{
        NSWindow *w = NSApp.keyWindow;
        if (!w || ![w.title containsString:@"GPUI Replay"]) { exit(3); }
        click(w, 350, 22);                    // Pause
        after(1.0, ^{ click(w, 165, 22); });  // Hide bar
        after(3.0, ^{ click(w, 500, 300); }); // Show by clicking the picture
        after(4.0, ^{ click(w, 350, 22); });  // Resume
    });
}
