// Run only via profile-macos.py --show-window --drag. Posting to a PID alone
// bypasses WindowServer tracking, so verify the target before pressing.
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#include <libproc.h>
#include <mach/mach_time.h>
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

// Our events enter at the session tap. Only hardware activity should
// interrupt the run, including a key press that leaves the cursor still.
static bool active(int64_t since) {
    double idle = CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateHIDSystemState, kCGAnyInputEventType);
    return interrupted || idle < 2 || idle * 1e9 < (int64_t)clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - since;
}

static double cpu_ms(pid_t pid) {
    struct rusage_info_v4 info;
    mach_timebase_info_data_t timebase;
    if (proc_pid_rusage(pid, RUSAGE_INFO_V4, (rusage_info_t *)&info) != 0 ||
        mach_timebase_info(&timebase) != KERN_SUCCESS)
        return -1;
    return (double)(info.ri_user_time + info.ri_system_time) * timebase.numer / timebase.denom / 1e6;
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
    int64_t guard = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    if (active(guard) ||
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
    // Use the same interval for widget CPU and tracking. Exclude pickup
    // and settling time, including the sleeps on either side of the move.
    double before = cpu_ms(pid);
    int64_t begin = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    int changes = 0, missed = 0;
    CGRect last = start;
    double errors[120];
    for (int i = 0; i < 120 && before >= 0; ++i) {
        if (active(guard)) {
            interrupted = 1;
            break;
        }
        point.x += 2;
        post(kCGEventLeftMouseDragged, point);
        int64_t deadline = begin + (i + 1) * 1000000000LL / 120;
        int64_t remaining = deadline - (int64_t)clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        if (remaining > 0) usleep(remaining / 1000);
        CGRect current = frame(window);
        int64_t sampled = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        if (sampled > deadline + 1000000000LL / 120 && ++missed > 6) break;
        CGPoint actual = pointer();
        if (!CGSizeEqualToSize(current.size, start.size) || hypot(actual.x - point.x, actual.y - point.y) > 8) {
            interrupted = 1;
            break;
        }
        if (current.origin.x != last.origin.x) ++changes;
        errors[i] = hypot(current.origin.x - start.origin.x - (point.x - grab.x), current.origin.y - start.origin.y);
        last = current;
    }
    double elapsed = ((int64_t)clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - begin) / 1e6;
    double after = cpu_ms(pid);
    // Always release at the current location, even after interruption.
    CGPoint release = pointer();
    post(kCGEventLeftMouseUp, release);
    usleep(100000);
    if (active(guard) || !CGPointEqualToPoint(pointer(), release)) {
        fprintf(stderr, "Drag interrupted. Leaving the cursor where it is.\n");
        return 1;
    }
    CGWarpMouseCursorPosition(original);
    if (before < 0 || after <= before) {
        fprintf(stderr, "Could not measure widget CPU during motion\n");
        return 1;
    }
    if (missed > 6 || elapsed > 1050) {
        fprintf(stderr, "Drag sampling too slow: %.1f ms, %d missed deadlines\n", elapsed, missed);
        return 1;
    }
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
    printf("%.6f %d %.1f %.1f %d\n", after - before, changes, errors[113], elapsed, missed);
    return 0;
}

int main(int argc, char **argv) {
    signal(SIGINT, stop);
    signal(SIGTERM, stop);
    signal(SIGHUP, stop);
    signal(SIGQUIT, stop);
    @autoreleasepool {
        return argc == 2 && atoi(argv[1]) > 0 ? drag(atoi(argv[1])) : 1;
    }
}
