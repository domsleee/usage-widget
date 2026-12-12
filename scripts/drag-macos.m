// Run only via profile-macos.py --show-window --drag. Posting to a PID alone
// bypasses WindowServer tracking, so verify the target before pressing.
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#include <signal.h>
#include <unistd.h>

static volatile sig_atomic_t interrupted;
static void stop(int sig) { interrupted = sig; }

static CGRect bounds(NSDictionary *window) {
    CGRect rect = CGRectZero;
    if (window)
        CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)window[(id)kCGWindowBounds], &rect);
    return rect;
}

static CGRect frame(CGWindowID window) {
    NSArray *info = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, window));
    return bounds(info.firstObject);
}

static CGPoint pointer(void) {
    CGEventRef event = CGEventCreate(NULL);
    CGPoint point = CGEventGetLocation(event);
    CFRelease(event);
    return point;
}

static void post(CGEventType type, CGPoint point) {
    CGEventRef event = CGEventCreateMouseEvent(NULL, type, point, kCGMouseButtonLeft);
    CGEventSetIntegerValueField(event, kCGMouseEventClickState, 1);
    if (type == kCGEventLeftMouseDragged)
        CGEventSetIntegerValueField(event, kCGMouseEventDeltaX, 2);
    CGEventPost(kCGSessionEventTap, event);
    CFRelease(event);
}

static int drag(pid_t pid) {
    if (!CGPreflightPostEventAccess()) {
        fprintf(stderr, "Drag needs Accessibility access to post mouse events\n");
        return 1;
    }
    NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, 0));
    NSDictionary *widget = nil;
    for (NSDictionary *w in windows) {
        if ([w[(id)kCGWindowOwnerPID] intValue] == pid && bounds(w).size.width >= 100 && bounds(w).size.height > 30) {
            widget = w;
            break;
        }
    }
    CGRect start = bounds(widget);
    CGPoint grab = CGPointMake(start.origin.x + 20, start.origin.y + 5);
    CGRect screen = CGDisplayBounds(CGMainDisplayID());
    if (!widget || !CGRectContainsRect(screen, start) || !CGRectContainsRect(screen, CGRectOffset(start, 240, 0))) {
        fprintf(stderr, "Need a visible test widget with room to drag 240 pt right\n");
        return 1;
    }
    for (NSDictionary *w in windows) {
        if (w == widget) break;
        if (CGRectContainsPoint(bounds(w), grab)) {
            fprintf(stderr, "Test widget is covered\n");
            return 1;
        }
    }
    CGEventSourceStateID state = kCGEventSourceStateCombinedSessionState;
    if (interrupted ||
        CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateHIDSystemState, kCGAnyInputEventType) < 2 ||
        CGEventSourceButtonState(state, kCGMouseButtonLeft) || CGEventSourceButtonState(state, kCGMouseButtonRight) ||
        CGEventSourceButtonState(state, kCGMouseButtonCenter) ||
        (CGEventSourceFlagsState(state) & (kCGEventFlagMaskControl | kCGEventFlagMaskCommand |
                                           kCGEventFlagMaskAlternate | kCGEventFlagMaskShift))) {
        fprintf(stderr, "Drag skipped because the pointer or keyboard is active\n");
        return 1;
    }

    CGWindowID window = [widget[(id)kCGWindowNumber] unsignedIntValue];
    CGPoint original = pointer(), point = grab;
    post(kCGEventLeftMouseDown, grab);
    usleep(50000);
    int64_t begin = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    int changes = 0;
    CGRect last = start;
    double errors[120];
    for (int i = 0; i < 120 && !interrupted; ++i) {
        point.x += 2;
        post(kCGEventLeftMouseDragged, point);
        int64_t deadline = begin + (i + 1) * 1000000000LL / 120;
        int64_t remaining = deadline - (int64_t)clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        if (remaining > 0) usleep(remaining / 1000);
        CGRect current = frame(window);
        CGPoint actual = pointer();
        if (!CGSizeEqualToSize(current.size, start.size) || hypot(actual.x - point.x, actual.y - point.y) > 8) {
            interrupted = 1;
            point = actual;
            break;
        }
        if (current.origin.x != last.origin.x) ++changes;
        errors[i] = hypot(current.origin.x - start.origin.x - (point.x - grab.x), current.origin.y - start.origin.y);
        last = current;
    }
    post(kCGEventLeftMouseUp, point);
    usleep(100000);
    if (!interrupted) CGWarpMouseCursorPosition(original);
    CGRect end = frame(window);
    if (interrupted || changes < 30 || !CGRectEqualToRect(end, CGRectOffset(start, 240, 0))) {
        fprintf(stderr, "Drag interrupted or failed: %d changes, %.0f of 240 pt\n", changes, end.origin.x - start.origin.x);
        return 1;
    }
    qsort_b(errors, 120, sizeof(double), ^int(const void *a, const void *b) {
        double x = *(const double *)a, y = *(const double *)b;
        return (x > y) - (x < y);
    });
    // The 114th ordered sample is p95. Reject tracking more than four steps behind.
    if (errors[113] > 8) {
        fprintf(stderr, "p95 drag error %.1f pt exceeds 8 pt\n", errors[113]);
        return 1;
    }
    printf("%d %.1f\n", changes, errors[113]);
    return 0;
}

int main(int argc, char **argv) {
    signal(SIGINT, stop);
    signal(SIGTERM, stop);
    @autoreleasepool {
        return argc == 2 && atoi(argv[1]) > 0 ? drag(atoi(argv[1])) : 1;
    }
}
