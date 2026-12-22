#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <WebKit/WebKit.h>
#import <objc/runtime.h>

#include <arpa/inet.h>
#include <netinet/in.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

/* -------------------------------------------------------------------------- */
/* Real-input age monitor (local events through NSApp only; never synthetic)  */
/* -------------------------------------------------------------------------- */

static _Atomic uint64_t g_last_real_input_uptime_bits = 0;
static _Atomic int32_t g_has_real_input = 0;
static id g_real_input_monitor = nil;
static const char *g_selftest_probe_js = NULL;
static _Atomic NSInteger g_next_event_number = 1000;

static uint64_t double_to_u64(double v) {
    uint64_t bits = 0;
    memcpy(&bits, &v, sizeof(bits));
    return bits;
}

static double u64_to_double(uint64_t bits) {
    double v = 0.0;
    memcpy(&v, &bits, sizeof(v));
    return v;
}

static void didactum_ensure_real_input_monitor(void) {
    if (g_real_input_monitor != nil) {
        return;
    }
    NSEventMask mask = NSEventMaskLeftMouseDown | NSEventMaskRightMouseDown |
                       NSEventMaskOtherMouseDown | NSEventMaskKeyDown |
                       NSEventMaskScrollWheel | NSEventMaskLeftMouseDragged;
    g_real_input_monitor = [NSEvent
        addLocalMonitorForEventsMatchingMask:mask
                                     handler:^NSEvent *(NSEvent *event) {
                                         double now = [NSProcessInfo processInfo].systemUptime;
                                         atomic_store(&g_last_real_input_uptime_bits,
                                                      double_to_u64(now));
                                         atomic_store(&g_has_real_input, 1);
                                         return event;
                                     }];
}

double didactum_control_real_input_age(void) {
    // A held, motionless drag sends no events, and the learner is still using the app.
    if (CGEventSourceButtonState(kCGEventSourceStateHIDSystemState, kCGMouseButtonLeft)) {
        return 0.0;
    }
    if (atomic_load(&g_has_real_input) == 0) {
        return 1e9;
    }
    double last = u64_to_double(atomic_load(&g_last_real_input_uptime_bits));
    double now = [NSProcessInfo processInfo].systemUptime;
    double age = now - last;
    return age < 0.0 ? 0.0 : age;
}

void didactum_control_set_selftest_probe(const char *probe_js) {
    g_selftest_probe_js = probe_js;
}

/* -------------------------------------------------------------------------- */
/* Per-WKWebView state & isolated WKContentWorld message handler              */
/* -------------------------------------------------------------------------- */

@interface DidactumControlFrameRecord : NSObject
@property(nonatomic, strong) WKFrameInfo *frameInfo;
@property(nonatomic, copy) NSString *href;
@end

@implementation DidactumControlFrameRecord
@end

@class DidactumControlMessageHandler;

@interface DidactumControlState : NSObject
@property(nonatomic, assign) BOOL installed;
@property(nonatomic, strong) WKContentWorld *world;
@property(nonatomic, strong) DidactumControlMessageHandler *messageHandler;
@property(nonatomic, strong) NSMutableArray<DidactumControlFrameRecord *> *frames;
@property(nonatomic, copy, nullable) NSString *expectedStageSrc;
@property(nonatomic, strong, nullable) WKFrameInfo *lessonFrame;
@property(nonatomic, copy, nullable) NSString *probeSource;
@end

@interface DidactumControlMessageHandler : NSObject <WKScriptMessageHandler>
@property(nonatomic, weak) DidactumControlState *state;
@end

static NSString *didactum_strip_fragment(NSString *url) {
    if (url == nil) {
        return @"";
    }
    NSRange hash = [url rangeOfString:@"#"];
    if (hash.location == NSNotFound) {
        return url;
    }
    return [url substringToIndex:hash.location];
}

static BOOL didactum_urls_match_without_fragment(NSString *a, NSString *b) {
    if (a.length == 0 || b.length == 0) {
        return NO;
    }
    return [didactum_strip_fragment(a) isEqualToString:didactum_strip_fragment(b)];
}

@implementation DidactumControlState
- (instancetype)init {
    self = [super init];
    if (self) {
        _frames = [NSMutableArray array];
    }
    return self;
}

- (nullable WKFrameInfo *)resolveLessonFrame {
    if (self.expectedStageSrc.length > 0) {
        for (NSInteger i = (NSInteger)self.frames.count - 1; i >= 0; i--) {
            DidactumControlFrameRecord *rec = self.frames[(NSUInteger)i];
            if (didactum_urls_match_without_fragment(rec.href, self.expectedStageSrc)) {
                self.lessonFrame = rec.frameInfo;
                return rec.frameInfo;
            }
        }
        return nil;
    }
    if (self.lessonFrame != nil) {
        return self.lessonFrame;
    }
    if (self.frames.count > 0) {
        return self.frames.lastObject.frameInfo;
    }
    return nil;
}

- (void)dropLessonFrame:(WKFrameInfo *)frame {
    if (frame == nil) {
        self.lessonFrame = nil;
        return;
    }
    if (self.lessonFrame == frame) {
        self.lessonFrame = nil;
    }
    for (NSInteger i = (NSInteger)self.frames.count - 1; i >= 0; i--) {
        if (self.frames[(NSUInteger)i].frameInfo == frame) {
            [self.frames removeObjectAtIndex:(NSUInteger)i];
        }
    }
}
@end

@implementation DidactumControlMessageHandler
- (void)userContentController:(WKUserContentController *)userContentController
      didReceiveScriptMessage:(WKScriptMessage *)message {
    (void)userContentController;
    DidactumControlState *state = self.state;
    if (state == nil) {
        return;
    }
    if (![message.body isKindOfClass:[NSDictionary class]]) {
        return;
    }
    NSDictionary *dict = (NSDictionary *)message.body;
    if (dict[@"hello"] == nil) {
        return;
    }
    WKFrameInfo *fi = message.frameInfo;
    if (fi == nil || fi.isMainFrame) {
        return;
    }
    NSString *href = nil;
    if ([dict[@"href"] isKindOfClass:[NSString class]]) {
        href = (NSString *)dict[@"href"];
    }
    if (href.length == 0 && fi.request.URL.absoluteString.length > 0) {
        href = fi.request.URL.absoluteString;
    }
    if (href == nil) {
        href = @"";
    }

    for (NSInteger i = (NSInteger)state.frames.count - 1; i >= 0; i--) {
        if (state.frames[(NSUInteger)i].frameInfo == fi) {
            [state.frames removeObjectAtIndex:(NSUInteger)i];
        }
    }
    DidactumControlFrameRecord *rec = [[DidactumControlFrameRecord alloc] init];
    rec.frameInfo = fi;
    rec.href = href;
    [state.frames addObject:rec];
    while (state.frames.count > 24) {
        [state.frames removeObjectAtIndex:0];
    }

    if (state.expectedStageSrc.length > 0 &&
        didactum_urls_match_without_fragment(href, state.expectedStageSrc)) {
        state.lessonFrame = fi;
    }
}
@end

static const void *kDidactumControlStateKey = &kDidactumControlStateKey;

static DidactumControlState *didactum_state_for_webview(WKWebView *wk, BOOL create) {
    if (wk == nil) {
        return nil;
    }
    DidactumControlState *state = objc_getAssociatedObject(wk, kDidactumControlStateKey);
    if (state == nil && create) {
        state = [[DidactumControlState alloc] init];
        objc_setAssociatedObject(wk, kDidactumControlStateKey, state,
                                 OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    }
    return state;
}

/* -------------------------------------------------------------------------- */
/* Public C API                                                               */
/* -------------------------------------------------------------------------- */

void didactum_control_install(void *wk_ptr, const char *probe_js) {
    if (wk_ptr == NULL || probe_js == NULL) {
        return;
    }
    WKWebView *wk = (__bridge WKWebView *)wk_ptr;
    didactum_ensure_real_input_monitor();

    DidactumControlState *state = didactum_state_for_webview(wk, YES);
    if (state.installed) {
        return;
    }

    NSString *jsSource = [NSString stringWithUTF8String:probe_js];
    if (jsSource == nil) {
        return;
    }

    WKContentWorld *world = [WKContentWorld worldWithName:@"didactum-control"];
    DidactumControlMessageHandler *handler = [[DidactumControlMessageHandler alloc] init];
    handler.state = state;

    WKUserContentController *ucc = wk.configuration.userContentController;
    [ucc removeScriptMessageHandlerForName:@"dctl" contentWorld:world];
    [ucc addScriptMessageHandler:handler contentWorld:world name:@"dctl"];

    WKUserScript *userScript =
        [[WKUserScript alloc] initWithSource:jsSource
                               injectionTime:WKUserScriptInjectionTimeAtDocumentEnd
                            forMainFrameOnly:NO
                              inContentWorld:world];
    [ucc addUserScript:userScript];

    state.world = world;
    state.messageHandler = handler;
    state.probeSource = jsSource;
    state.installed = YES;

    // A WKUserScript added after the main document has already loaded does not run in it;
    // evaluate once immediately in the isolated content world (idempotent inside probe.js).
    [wk evaluateJavaScript:jsSource
                   inFrame:nil
            inContentWorld:world
         completionHandler:^(id _Nullable result, NSError *_Nullable error) {
             (void)result;
             (void)error;
         }];
}

void didactum_control_snapshot(
    void *wk_ptr,
    double x,
    double y,
    double w,
    double h,
    double max_edge,
    void *ctx,
    void (*done)(void *ctx, const uint8_t *png, size_t len, const char *err)) {
    if (done == NULL) {
        return;
    }
    if (wk_ptr == NULL) {
        done(ctx, NULL, 0, "no webview");
        return;
    }
    WKWebView *wk = (__bridge WKWebView *)wk_ptr;
    NSWindow *win = wk.window;
    if (win == nil) {
        done(ctx, NULL, 0, "no window");
        return;
    }
    if ([win isMiniaturized]) {
        done(ctx, NULL, 0, "window minimised");
        return;
    }

    NSRect bounds = wk.bounds;
    if (bounds.size.width <= 0 || bounds.size.height <= 0) {
        done(ctx, NULL, 0, "empty webview");
        return;
    }

    WKSnapshotConfiguration *cfg = [[WKSnapshotConfiguration alloc] init];
    CGFloat rw = bounds.size.width;
    CGFloat rh = bounds.size.height;
    if (w > 0.0 && h > 0.0) {
        CGFloat cx = fmax(0.0, fmin(x, bounds.size.width));
        CGFloat cy = fmax(0.0, fmin(y, bounds.size.height));
        CGFloat cw = fmin(w, bounds.size.width - cx);
        CGFloat ch = fmin(h, bounds.size.height - cy);
        if (cw <= 0.0 || ch <= 0.0) {
            done(ctx, NULL, 0, "snapshot rect outside webview");
            return;
        }
        cfg.rect = CGRectMake(cx, cy, cw, ch);
        rw = cw;
        rh = ch;
    } else {
        cfg.rect = CGRectNull;
    }

    CGFloat scale = win.backingScaleFactor > 0.0 ? win.backingScaleFactor : 1.0;
    if (max_edge > 0.0 && rw > 0.0 && rh > 0.0) {
        CGFloat long_px = fmax(rw, rh) * scale;
        if (long_px > max_edge) {
            CGFloat ratio = max_edge / long_px;
            cfg.snapshotWidth = @(fmax(1.0, floor(rw * ratio)));
        }
    }

    [wk takeSnapshotWithConfiguration:cfg
                    completionHandler:^(NSImage *_Nullable image, NSError *_Nullable error) {
                        if (error != nil || image == nil) {
                            const char *msg = error ? error.localizedDescription.UTF8String
                                                    : "snapshot returned nil image";
                            done(ctx, NULL, 0, msg ? msg : "snapshot failed");
                            return;
                        }
                        CGImageRef cgImg = [image CGImageForProposedRect:NULL
                                                                 context:nil
                                                                   hints:nil];
                        if (cgImg == NULL) {
                            done(ctx, NULL, 0, "failed to extract CGImage from snapshot");
                            return;
                        }
                        NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithCGImage:cgImg];
                        NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG
                                                        properties:@{}];
                        if (png == nil || png.length == 0) {
                            done(ctx, NULL, 0, "failed to encode snapshot PNG");
                            return;
                        }
                        done(ctx, (const uint8_t *)png.bytes, (size_t)png.length, NULL);
                    }];
}

void didactum_control_eval(
    void *wk_ptr,
    int32_t frame,
    const char *command,
    const char *args_json,
    void *ctx,
    void (*done)(void *ctx, const char *json, const char *err)) {
    if (done == NULL) {
        return;
    }
    if (wk_ptr == NULL || command == NULL) {
        done(ctx, NULL, "invalid arguments");
        return;
    }
    WKWebView *wk = (__bridge WKWebView *)wk_ptr;
    DidactumControlState *state = didactum_state_for_webview(wk, NO);
    if (state == nil || !state.installed || state.world == nil) {
        done(ctx, NULL, "control probe not installed");
        return;
    }

    NSString *cmdStr = [NSString stringWithUTF8String:command];
    if (cmdStr == nil) {
        done(ctx, NULL, "invalid utf8 command");
        return;
    }

    id parsedArgs = @{};
    if (args_json != NULL && args_json[0] != '\0') {
        NSData *argData = [NSData dataWithBytes:args_json length:strlen(args_json)];
        NSError *jsonErr = nil;
        id obj = [NSJSONSerialization JSONObjectWithData:argData
                                                 options:NSJSONReadingFragmentsAllowed
                                                   error:&jsonErr];
        if (jsonErr != nil) {
            done(ctx, NULL, "invalid args_json");
            return;
        }
        if (obj != nil) {
            parsedArgs = obj;
        }
    }

    WKFrameInfo *targetFrame = nil;
    if (frame == 0) {
        targetFrame = nil;
    } else if (frame == 1) {
        targetFrame = [state resolveLessonFrame];
        if (targetFrame == nil) {
            done(ctx, NULL, "no lesson frame");
            return;
        }
    } else {
        done(ctx, NULL, "invalid frame index");
        return;
    }

    static NSString *const kEvalBody = @"return window.__dctl.run(command, args)";
    NSDictionary *jsArgs = @{
        @"command" : cmdStr,
        @"args" : parsedArgs,
    };

    [wk callAsyncJavaScript:kEvalBody
                  arguments:jsArgs
                    inFrame:targetFrame
             inContentWorld:state.world
          completionHandler:^(id _Nullable result, NSError *_Nullable error) {
              if (error != nil) {
                  if (frame == 1) {
                      [state dropLessonFrame:targetFrame];
                  }
                  NSString *detail = error.userInfo[@"WKJavaScriptExceptionMessage"];
                  NSString *msg = (detail.length > 0) ? detail : error.localizedDescription;
                  done(ctx, NULL, msg ? msg.UTF8String : "eval failed");
                  return;
              }

              if (frame == 0 && [cmdStr isEqualToString:@"stage"] &&
                  [result isKindOfClass:[NSDictionary class]]) {
                  id rawSrc = ((NSDictionary *)result)[@"src"];
                  if ([rawSrc isKindOfClass:[NSString class]] && ((NSString *)rawSrc).length > 0) {
                      state.expectedStageSrc = (NSString *)rawSrc;
                      [state resolveLessonFrame];
                  } else {
                      state.expectedStageSrc = nil;
                      state.lessonFrame = nil;
                  }
              }

              id toSerialize = (result == nil) ? [NSNull null] : result;
              NSError *serErr = nil;
              NSData *data = [NSJSONSerialization
                  dataWithJSONObject:toSerialize
                             options:NSJSONWritingFragmentsAllowed
                               error:&serErr];
              if (serErr != nil || data == nil) {
                  done(ctx, NULL, "failed to serialize eval result");
                  return;
              }
              NSString *outStr = [[NSString alloc] initWithData:data
                                                       encoding:NSUTF8StringEncoding];
              done(ctx, outStr ? outStr.UTF8String : "null", NULL);
          }];
}

int32_t didactum_control_mouse(void *wk_ptr, double x, double y, int32_t kind) {
    if (wk_ptr == NULL) {
        return -1;
    }
    WKWebView *wk = (__bridge WKWebView *)wk_ptr;
    NSWindow *win = wk.window;
    if (win == nil) {
        return -2;
    }

    NSPoint viewPt = wk.isFlipped ? NSMakePoint(x, y)
                                  : NSMakePoint(x, wk.bounds.size.height - y);
    NSPoint winPt = [wk convertPoint:viewPt toView:nil];
    NSTimeInterval ts = [NSProcessInfo processInfo].systemUptime;
    NSInteger winNum = win.windowNumber;

    NSEvent * (^makeEvent)(NSEventType, NSInteger, float) =
        ^NSEvent *(NSEventType type, NSInteger clicks, float pressure) {
            NSInteger evNum = atomic_fetch_add(&g_next_event_number, 1);
            return [NSEvent mouseEventWithType:type
                                      location:winPt
                                 modifierFlags:0
                                     timestamp:ts
                                  windowNumber:winNum
                                       context:nil
                                   eventNumber:evNum
                                    clickCount:clicks
                                      pressure:pressure];
        };

    switch (kind) {
        case 0: { // click
            NSEvent *down = makeEvent(NSEventTypeLeftMouseDown, 1, 1.0f);
            NSEvent *up = makeEvent(NSEventTypeLeftMouseUp, 1, 0.0f);
            [wk mouseDown:down];
            [wk mouseUp:up];
            return 0;
        }
        case 1: { // double click
            [wk mouseDown:makeEvent(NSEventTypeLeftMouseDown, 1, 1.0f)];
            [wk mouseUp:makeEvent(NSEventTypeLeftMouseUp, 1, 0.0f)];
            [wk mouseDown:makeEvent(NSEventTypeLeftMouseDown, 2, 1.0f)];
            [wk mouseUp:makeEvent(NSEventTypeLeftMouseUp, 2, 0.0f)];
            return 0;
        }
        case 2: { // move / hover
            [wk mouseMoved:makeEvent(NSEventTypeMouseMoved, 0, 0.0f)];
            return 0;
        }
        case 3: { // down
            [wk mouseDown:makeEvent(NSEventTypeLeftMouseDown, 1, 1.0f)];
            return 0;
        }
        case 4: { // drag
            [wk mouseDragged:makeEvent(NSEventTypeLeftMouseDragged, 1, 1.0f)];
            return 0;
        }
        case 5: { // up
            [wk mouseUp:makeEvent(NSEventTypeLeftMouseUp, 1, 0.0f)];
            return 0;
        }
        default:
            return -3;
    }
}

static unsigned short didactum_keycode_for_ascii(unichar ch) {
    switch (ch) {
        case 'a': return kVK_ANSI_A;
        case 's': return kVK_ANSI_S;
        case 'd': return kVK_ANSI_D;
        case 'f': return kVK_ANSI_F;
        case 'h': return kVK_ANSI_H;
        case 'g': return kVK_ANSI_G;
        case 'z': return kVK_ANSI_Z;
        case 'x': return kVK_ANSI_X;
        case 'c': return kVK_ANSI_C;
        case 'v': return kVK_ANSI_V;
        case 'b': return kVK_ANSI_B;
        case 'q': return kVK_ANSI_Q;
        case 'w': return kVK_ANSI_W;
        case 'e': return kVK_ANSI_E;
        case 'r': return kVK_ANSI_R;
        case 'y': return kVK_ANSI_Y;
        case 't': return kVK_ANSI_T;
        case '1': return kVK_ANSI_1;
        case '2': return kVK_ANSI_2;
        case '3': return kVK_ANSI_3;
        case '4': return kVK_ANSI_4;
        case '6': return kVK_ANSI_6;
        case '5': return kVK_ANSI_5;
        case '=': return kVK_ANSI_Equal;
        case '9': return kVK_ANSI_9;
        case '7': return kVK_ANSI_7;
        case '-': return kVK_ANSI_Minus;
        case '8': return kVK_ANSI_8;
        case '0': return kVK_ANSI_0;
        case ']': return kVK_ANSI_RightBracket;
        case 'o': return kVK_ANSI_O;
        case 'u': return kVK_ANSI_U;
        case '[': return kVK_ANSI_LeftBracket;
        case 'i': return kVK_ANSI_I;
        case 'p': return kVK_ANSI_P;
        case 'l': return kVK_ANSI_L;
        case 'j': return kVK_ANSI_J;
        case '\'': return kVK_ANSI_Quote;
        case 'k': return kVK_ANSI_K;
        case ';': return kVK_ANSI_Semicolon;
        case '\\': return kVK_ANSI_Backslash;
        case ',': return kVK_ANSI_Comma;
        case '/': return kVK_ANSI_Slash;
        case 'n': return kVK_ANSI_N;
        case 'm': return kVK_ANSI_M;
        case '.': return kVK_ANSI_Period;
        case '`': return kVK_ANSI_Grave;
        default: return 0;
    }
}

int32_t didactum_control_key(void *wk_ptr, const char *key, uint32_t modifiers) {
    if (wk_ptr == NULL || key == NULL) {
        return -1;
    }
    WKWebView *wk = (__bridge WKWebView *)wk_ptr;
    NSWindow *win = wk.window;
    if (win == nil) {
        return -2;
    }

    NSString *keyStr = [NSString stringWithUTF8String:key];
    if (keyStr.length == 0) {
        return -3;
    }

    NSEventModifierFlags flags = 0;
    if (modifiers & 1U) flags |= NSEventModifierFlagShift;
    if (modifiers & 2U) flags |= NSEventModifierFlagControl;
    if (modifiers & 4U) flags |= NSEventModifierFlagOption;
    if (modifiers & 8U) flags |= NSEventModifierFlagCommand;

    NSString *chars = nil;
    NSString *charsNoMod = nil;
    unsigned short keyCode = 0;

    if ([keyStr isEqualToString:@"Enter"] || [keyStr isEqualToString:@"Return"]) {
        chars = @"\r";
        charsNoMod = @"\r";
        keyCode = kVK_Return;
    } else if ([keyStr isEqualToString:@"Escape"]) {
        chars = @"\x1b";
        charsNoMod = @"\x1b";
        keyCode = kVK_Escape;
    } else if ([keyStr isEqualToString:@"Tab"]) {
        chars = @"\t";
        charsNoMod = @"\t";
        keyCode = kVK_Tab;
    } else if ([keyStr isEqualToString:@"Backspace"]) {
        chars = @"\x7f";
        charsNoMod = @"\x7f";
        keyCode = kVK_Delete;
    } else if ([keyStr isEqualToString:@"Delete"]) {
        unichar ch = NSDeleteFunctionKey;
        chars = [NSString stringWithCharacters:&ch length:1];
        charsNoMod = chars;
        keyCode = kVK_ForwardDelete;
        flags |= NSEventModifierFlagFunction;
    } else if ([keyStr isEqualToString:@"Space"] || [keyStr isEqualToString:@" "]) {
        chars = @" ";
        charsNoMod = @" ";
        keyCode = kVK_Space;
    } else if ([keyStr isEqualToString:@"ArrowLeft"]) {
        unichar ch = NSLeftArrowFunctionKey;
        chars = [NSString stringWithCharacters:&ch length:1];
        charsNoMod = chars;
        keyCode = kVK_LeftArrow;
        flags |= NSEventModifierFlagNumericPad | NSEventModifierFlagFunction;
    } else if ([keyStr isEqualToString:@"ArrowRight"]) {
        unichar ch = NSRightArrowFunctionKey;
        chars = [NSString stringWithCharacters:&ch length:1];
        charsNoMod = chars;
        keyCode = kVK_RightArrow;
        flags |= NSEventModifierFlagNumericPad | NSEventModifierFlagFunction;
    } else if ([keyStr isEqualToString:@"ArrowUp"]) {
        unichar ch = NSUpArrowFunctionKey;
        chars = [NSString stringWithCharacters:&ch length:1];
        charsNoMod = chars;
        keyCode = kVK_UpArrow;
        flags |= NSEventModifierFlagNumericPad | NSEventModifierFlagFunction;
    } else if ([keyStr isEqualToString:@"ArrowDown"]) {
        unichar ch = NSDownArrowFunctionKey;
        chars = [NSString stringWithCharacters:&ch length:1];
        charsNoMod = chars;
        keyCode = kVK_DownArrow;
        flags |= NSEventModifierFlagNumericPad | NSEventModifierFlagFunction;
    } else if ([keyStr isEqualToString:@"Home"]) {
        unichar ch = NSHomeFunctionKey;
        chars = [NSString stringWithCharacters:&ch length:1];
        charsNoMod = chars;
        keyCode = kVK_Home;
        flags |= NSEventModifierFlagFunction;
    } else if ([keyStr isEqualToString:@"End"]) {
        unichar ch = NSEndFunctionKey;
        chars = [NSString stringWithCharacters:&ch length:1];
        charsNoMod = chars;
        keyCode = kVK_End;
        flags |= NSEventModifierFlagFunction;
    } else if ([keyStr isEqualToString:@"PageUp"]) {
        unichar ch = NSPageUpFunctionKey;
        chars = [NSString stringWithCharacters:&ch length:1];
        charsNoMod = chars;
        keyCode = kVK_PageUp;
        flags |= NSEventModifierFlagFunction;
    } else if ([keyStr isEqualToString:@"PageDown"]) {
        unichar ch = NSPageDownFunctionKey;
        chars = [NSString stringWithCharacters:&ch length:1];
        charsNoMod = chars;
        keyCode = kVK_PageDown;
        flags |= NSEventModifierFlagFunction;
    } else if (keyStr.length == 1) {
        chars = keyStr;
        charsNoMod = [keyStr lowercaseString];
        keyCode = didactum_keycode_for_ascii([charsNoMod characterAtIndex:0]);
    } else {
        return -4;
    }

    NSTimeInterval ts = [NSProcessInfo processInfo].systemUptime;
    NSInteger winNum = win.windowNumber;
    NSEvent *down = [NSEvent keyEventWithType:NSEventTypeKeyDown
                                     location:NSZeroPoint
                                modifierFlags:flags
                                    timestamp:ts
                                 windowNumber:winNum
                                      context:nil
                                   characters:chars
                  charactersIgnoringModifiers:charsNoMod
                                    isARepeat:NO
                                      keyCode:keyCode];
    NSEvent *up = [NSEvent keyEventWithType:NSEventTypeKeyUp
                                   location:NSZeroPoint
                              modifierFlags:flags
                                  timestamp:ts
                               windowNumber:winNum
                                    context:nil
                                 characters:chars
                charactersIgnoringModifiers:charsNoMod
                                  isARepeat:NO
                                    keyCode:keyCode];
    [wk keyDown:down];
    [wk keyUp:up];
    return 0;
}

int32_t didactum_control_text(void *wk_ptr, const char *utf8) {
    if (wk_ptr == NULL || utf8 == NULL) {
        return -1;
    }
    WKWebView *wk = (__bridge WKWebView *)wk_ptr;
    NSString *text = [NSString stringWithUTF8String:utf8];
    if (text == nil) {
        return -2;
    }
    if (![wk conformsToProtocol:@protocol(NSTextInputClient)]) {
        return -3;
    }
    [(id<NSTextInputClient>)wk insertText:text replacementRange:NSMakeRange(NSNotFound, 0)];
    return 0;
}

/* -------------------------------------------------------------------------- */
/* Self-test fixture server & off-screen WKWebView checks (main thread)       */
/* -------------------------------------------------------------------------- */

typedef struct {
    int listen_fd;
    uint16_t port;
    _Atomic int stop;
    pthread_t thread;
} SelftestHttpServer;

static void selftest_send_http(int fd, const char *csp, const char *body) {
    size_t body_len = strlen(body);
    char header[1024];
    int hlen = snprintf(
        header, sizeof(header),
        "HTTP/1.1 200 OK\r\n"
        "Content-Type: text/html; charset=utf-8\r\n"
        "Content-Length: %zu\r\n"
        "Cache-Control: no-store\r\n"
        "%s"
        "Connection: close\r\n\r\n",
        body_len, csp ? csp : "");
    if (hlen > 0) {
        (void)write(fd, header, (size_t)hlen);
        (void)write(fd, body, body_len);
    }
}

static void *selftest_http_thread(void *arg) {
    SelftestHttpServer *srv = (SelftestHttpServer *)arg;
    char app_html[2048];
    snprintf(
        app_html, sizeof(app_html),
        "<!doctype html><html><head><meta charset='utf-8'>"
        "<style>html,body{margin:0;padding:0;width:600px;height:400px;overflow:hidden;background:#111;}"
        "section.stage{position:fixed;top:40px;left:0;width:600px;height:360px;}"
        "iframe{width:100%%;height:100%%;border:0;display:block;}</style></head>"
        "<body>"
        "<div data-control-chrome style='position:fixed;top:0;left:0;width:110px;height:36px;'>"
        "<button id='allow-btn' style='width:100px;height:30px;'>Allow</button>"
        "</div>"
        "<a id='ext-link' href='https://example.com' "
        "style='position:fixed;top:4px;left:130px;width:100px;height:28px;color:#fff;display:inline-block;'>External</a>"
        "<section class='stage' aria-label='Lesson stage'>"
        "<iframe sandbox='allow-scripts allow-forms allow-modals allow-downloads' "
        "src='http://127.0.0.1:%u/lesson.html'></iframe>"
        "</section>"
        "<div id='stage-overlay' style='display:none;position:fixed;top:90px;left:120px;width:200px;height:140px;background:#222;z-index:999;'>Settings</div>"
        "</body></html>",
        (unsigned)srv->port);

    const char *lesson_html =
        "<!doctype html><html><head><meta charset='utf-8'>"
        "<style>html,body{margin:0;padding:0;width:100%;height:100%;background:#ff0000;overflow:hidden;}</style>"
        "</head><body>"
        "<didactum-quiz style='display:block;position:fixed;left:0;top:240px;width:240px;height:24px;'>"
        "<script type='application/json' style='display:block;width:240px;height:20px;'>"
        "{\"answer\":\"SECRET_JSON_KEY_42\"}"
        "</script>"
        "</didactum-quiz>"
        "<div style='display:none'>HIDDEN_ANSWER_99</div>"
        "<button id='ans-btn' data-correct='SECRET_ATTR_77' "
        "style='position:fixed;top:20px;left:20px;width:160px;height:44px;'>Answer B</button>"
        "<input id='ans-input' type='text' placeholder='Type here' "
        "style='position:fixed;top:84px;left:20px;width:160px;height:32px;' />"
        "<a id='lesson-ext-link' href='https://example.com' "
        "style='position:fixed;top:20px;left:220px;width:140px;height:28px;color:#fff;display:inline-block;'>Lesson External</a>"
        "<div data-control-chrome style='position:fixed;top:60px;left:220px;width:140px;height:28px;'>"
        "<button id='lesson-chrome-btn' style='width:130px;height:26px;'>Lesson Chrome</button>"
        "</div>"
        "<p id='status' style='position:fixed;top:134px;left:20px;color:#fff;'>idle</p>"
        "<script>"
        "const btn = document.getElementById('ans-btn');"
        "const inp = document.getElementById('ans-input');"
        "const st = document.getElementById('status');"
        "btn.addEventListener('click', function(e) {"
        "  document.body.style.background = '#0000ff';"
        "  st.textContent = 'clicked:' + String(e.isTrusted);"
        "});"
        "inp.addEventListener('keydown', function(e) {"
        "  if (e.key === 'Enter') {"
        "    st.textContent = 'typed:' + inp.value + ':enter:' + String(e.isTrusted);"
        "  }"
        "});"
        "</script>"
        "</body></html>";

    const char *deck_html =
        "<!doctype html><html><head><meta charset='utf-8'></head><body>"
        "<script>try{history.replaceState(null,'','#1');}catch(e){}</script>"
        "<h1>Deck Slide One</h1>"
        "<p id='deck-hash'></p>"
        "<script>document.getElementById('deck-hash').textContent = location.hash || 'no-hash';</script>"
        "</body></html>";

    const char *lesson_csp =
        "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'\r\n";

    while (!atomic_load(&srv->stop)) {
        struct timeval tv;
        tv.tv_sec = 0;
        tv.tv_usec = 100000;
        fd_set rfds;
        FD_ZERO(&rfds);
        FD_SET(srv->listen_fd, &rfds);
        int ready = select(srv->listen_fd + 1, &rfds, NULL, NULL, &tv);
        if (ready <= 0) {
            continue;
        }
        int cfd = accept(srv->listen_fd, NULL, NULL);
        if (cfd < 0) {
            continue;
        }
        char req[1024];
        ssize_t n = read(cfd, req, sizeof(req) - 1);
        if (n > 0) {
            req[n] = '\0';
            if (strstr(req, "GET /lesson.html") != NULL) {
                selftest_send_http(cfd, lesson_csp, lesson_html);
            } else if (strstr(req, "GET /deck.html") != NULL) {
                selftest_send_http(cfd, lesson_csp, deck_html);
            } else {
                selftest_send_http(cfd, NULL, app_html);
            }
        }
        close(cfd);
    }
    return NULL;
}

static bool selftest_http_start(SelftestHttpServer *srv) {
    memset(srv, 0, sizeof(*srv));
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return false;
    int one = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = 0;
    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0 || listen(fd, 16) != 0) {
        close(fd);
        return false;
    }
    socklen_t alen = sizeof(addr);
    if (getsockname(fd, (struct sockaddr *)&addr, &alen) != 0) {
        close(fd);
        return false;
    }
    srv->listen_fd = fd;
    srv->port = ntohs(addr.sin_port);
    atomic_store(&srv->stop, 0);
    if (pthread_create(&srv->thread, NULL, selftest_http_thread, srv) != 0) {
        close(fd);
        return false;
    }
    return true;
}

static void selftest_http_stop(SelftestHttpServer *srv) {
    atomic_store(&srv->stop, 1);
    shutdown(srv->listen_fd, SHUT_RDWR);
    pthread_join(srv->thread, NULL);
    close(srv->listen_fd);
}

static void pump_runloop_ms(double ms) {
    NSDate *until = [NSDate dateWithTimeIntervalSinceNow:ms / 1000.0];
    while ([until timeIntervalSinceNow] > 0) {
        [[NSRunLoop currentRunLoop] runMode:NSDefaultRunLoopMode beforeDate:until];
    }
}

typedef struct {
    BOOL done;
    NSString *json;
    NSString *err;
} EvalWaiter;

static void selftest_eval_cb(void *ctx, const char *json, const char *err) {
    EvalWaiter *w = (EvalWaiter *)ctx;
    w->json = json ? [NSString stringWithUTF8String:json] : nil;
    w->err = err ? [NSString stringWithUTF8String:err] : nil;
    w->done = YES;
}

static id selftest_eval_sync(WKWebView *wk, int32_t frame, const char *cmd, const char *args_json,
                             NSString **out_err) {
    EvalWaiter w;
    w.done = NO;
    w.json = nil;
    w.err = nil;
    didactum_control_eval((__bridge void *)wk, frame, cmd, args_json, &w, selftest_eval_cb);
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:5.0];
    while (!w.done && [deadline timeIntervalSinceNow] > 0) {
        pump_runloop_ms(10);
    }
    if (!w.done) {
        if (out_err) *out_err = @"eval timeout";
        return nil;
    }
    if (w.err != nil) {
        if (out_err) *out_err = w.err;
        return nil;
    }
    if (w.json == nil) {
        return nil;
    }
    NSData *d = [w.json dataUsingEncoding:NSUTF8StringEncoding];
    NSError *jerr = nil;
    id parsed = [NSJSONSerialization JSONObjectWithData:d
                                                options:NSJSONReadingFragmentsAllowed
                                                  error:&jerr];
    if (jerr != nil) {
        if (out_err) *out_err = jerr.localizedDescription;
        return nil;
    }
    return parsed;
}

typedef struct {
    BOOL done;
    NSData *png;
    NSString *err;
} SnapWaiter;

static void selftest_snap_cb(void *ctx, const uint8_t *png, size_t len, const char *err) {
    SnapWaiter *w = (SnapWaiter *)ctx;
    if (png != NULL && len > 0) {
        w->png = [NSData dataWithBytes:png length:len];
    }
    w->err = err ? [NSString stringWithUTF8String:err] : nil;
    w->done = YES;
}

static NSData *selftest_snap_sync(WKWebView *wk, double x, double y, double w, double h,
                                  double max_edge, NSString **out_err) {
    SnapWaiter sw;
    sw.done = NO;
    sw.png = nil;
    sw.err = nil;
    didactum_control_snapshot((__bridge void *)wk, x, y, w, h, max_edge, &sw, selftest_snap_cb);
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:5.0];
    while (!sw.done && [deadline timeIntervalSinceNow] > 0) {
        pump_runloop_ms(10);
    }
    if (!sw.done) {
        if (out_err) *out_err = @"snapshot timeout";
        return nil;
    }
    if (sw.err != nil) {
        if (out_err) *out_err = sw.err;
        return nil;
    }
    return sw.png;
}

static bool sample_png_pixel(NSData *png, double fx, double fy, int *out_r, int *out_g, int *out_b) {
    if (png == nil || png.length < 8) return false;
    NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:png];
    if (rep == nil || rep.pixelsWide <= 0 || rep.pixelsHigh <= 0) return false;
    NSInteger px = (NSInteger)llround(fx * (double)(rep.pixelsWide - 1));
    NSInteger py = (NSInteger)llround(fy * (double)(rep.pixelsHigh - 1));
    if (px < 0) px = 0;
    if (py < 0) py = 0;
    if (px >= rep.pixelsWide) px = rep.pixelsWide - 1;
    if (py >= rep.pixelsHigh) py = rep.pixelsHigh - 1;
    NSColor *c = [[rep colorAtX:px y:py] colorUsingColorSpace:[NSColorSpace sRGBColorSpace]];
    if (c == nil) return false;
    *out_r = (int)llround(c.redComponent * 255.0);
    *out_g = (int)llround(c.greenComponent * 255.0);
    *out_b = (int)llround(c.blueComponent * 255.0);
    return true;
}

static bool should_run_check(const char *filter, const char *name) {
    if (filter == NULL || filter[0] == '\0') return true;
    return strstr(name, filter) != NULL;
}

int32_t didactum_control_selftest(const char *filter) {
    @autoreleasepool {
        if (g_selftest_probe_js == NULL || g_selftest_probe_js[0] == '\0') {
            fprintf(stderr, "FAIL selftest: probe_js not configured\n");
            return 1;
        }

        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];

        SelftestHttpServer srv;
        if (!selftest_http_start(&srv)) {
            fprintf(stderr, "FAIL selftest: could not start loopback server\n");
            return 1;
        }

        WKWebViewConfiguration *cfg = [[WKWebViewConfiguration alloc] init];
        WKWebView *wk = [[WKWebView alloc] initWithFrame:NSMakeRect(0, 0, 600, 400)
                                           configuration:cfg];
        NSWindow *win = [[NSWindow alloc]
            initWithContentRect:NSMakeRect(-20000, -20000, 600, 400)
                      styleMask:NSWindowStyleMaskBorderless
                        backing:NSBackingStoreBuffered
                          defer:NO];
        [win setReleasedWhenClosed:NO];
        [win setContentView:wk];
        [win orderBack:nil];

        didactum_control_install((__bridge void *)wk, g_selftest_probe_js);

        NSURL *url = [NSURL
            URLWithString:[NSString stringWithFormat:@"http://127.0.0.1:%u/app.html",
                                                     (unsigned)srv.port]];
        [wk loadRequest:[NSURLRequest requestWithURL:url]];

        // Wait until main frame stage reports iframe src AND lesson frame answers outline.
        BOOL ready = NO;
        NSDictionary *stageInfo = nil;
        NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:10.0];
        while ([deadline timeIntervalSinceNow] > 0) {
            pump_runloop_ms(30);
            NSString *err = nil;
            id st = selftest_eval_sync(wk, 0, "stage", "{}", &err);
            if ([st isKindOfClass:[NSDictionary class]] &&
                [((NSDictionary *)st)[@"src"] isKindOfClass:[NSString class]]) {
                stageInfo = (NSDictionary *)st;
                NSString *lerr = nil;
                id settle = selftest_eval_sync(wk, 1, "settle", "{\"quiet_ms\":50,\"cap_ms\":500}",
                                               &lerr);
                if (settle != nil && lerr == nil) {
                    ready = YES;
                    break;
                }
            }
        }

        if (!ready || stageInfo == nil) {
            fprintf(stderr, "FAIL selftest: fixture iframe did not become ready\n");
            [win close];
            selftest_http_stop(&srv);
            return 1;
        }

        int failures = 0;
        int ran = 0;

        NSDictionary *iframeBox = [stageInfo[@"iframe"] isKindOfClass:[NSDictionary class]]
                                      ? stageInfo[@"iframe"]
                                      : stageInfo;
        double ix = [iframeBox[@"x"] doubleValue];
        double iy = [iframeBox[@"y"] doubleValue];

        /* Check 1: test_snapshot_shows_frame_pixels */
        if (should_run_check(filter, "test_snapshot_shows_frame_pixels")) {
            ran++;
            NSString *err = nil;
            NSData *beforePng = selftest_snap_sync(wk, 0, 0, 0, 0, 1568, &err);
            int r1 = 0, g1 = 0, b1 = 0;
            bool okBefore = beforePng != nil && sample_png_pixel(beforePng, 0.85, 0.85, &r1, &g1, &b1);

            id btnLoc = selftest_eval_sync(wk, 1, "locate", "{\"text\":\"Answer B\",\"reveal\":true}", &err);
            bool clicked = false;
            if ([btnLoc isKindOfClass:[NSDictionary class]]) {
                double bx = ix + [btnLoc[@"x"] doubleValue] + [btnLoc[@"w"] doubleValue] * 0.5;
                double by = iy + [btnLoc[@"y"] doubleValue] + [btnLoc[@"h"] doubleValue] * 0.5;
                clicked = (didactum_control_mouse((__bridge void *)wk, bx, by, 0) == 0);
                pump_runloop_ms(150);
                (void)selftest_eval_sync(wk, 1, "settle", "{\"quiet_ms\":50,\"cap_ms\":500}", &err);
            }

            NSData *afterPng = selftest_snap_sync(wk, 0, 0, 0, 0, 1568, &err);
            int r2 = 0, g2 = 0, b2 = 0;
            bool okAfter = afterPng != nil && sample_png_pixel(afterPng, 0.85, 0.85, &r2, &g2, &b2);

            if (okBefore && clicked && okAfter && r1 > 200 && b1 < 50 && b2 > 200 && r2 < 50) {
                printf("ok test_snapshot_shows_frame_pixels\n");
            } else {
                fprintf(stderr,
                        "FAIL test_snapshot_shows_frame_pixels: before=(%d,%d,%d) after=(%d,%d,%d) clicked=%d err=%s\n",
                        r1, g1, b1, r2, g2, b2, clicked ? 1 : 0, err ? err.UTF8String : "none");
                failures++;
            }
        }

        /* Check 2: test_outline_hides_keys */
        if (should_run_check(filter, "test_outline_hides_keys")) {
            ran++;
            NSString *err = nil;
            id out = selftest_eval_sync(wk, 1, "outline", "{}", &err);
            NSArray *lines = ([out isKindOfClass:[NSDictionary class]] &&
                              [out[@"lines"] isKindOfClass:[NSArray class]])
                                 ? out[@"lines"]
                                 : nil;
            NSString *joined = lines ? [lines componentsJoinedByString:@"\n"] : @"";
            BOOL hasButton = [joined containsString:@"Answer B"];
            BOOL leaksJson = [joined containsString:@"SECRET_JSON_KEY_42"];
            BOOL leaksHidden = [joined containsString:@"HIDDEN_ANSWER_99"];
            BOOL leaksAttr = [joined containsString:@"SECRET_ATTR_77"];

            if (lines != nil && hasButton && !leaksJson && !leaksHidden && !leaksAttr) {
                printf("ok test_outline_hides_keys\n");
            } else {
                fprintf(stderr,
                        "FAIL test_outline_hides_keys: hasButton=%d leaksJson=%d leaksHidden=%d leaksAttr=%d err=%s\noutline:\n%s\n",
                        hasButton, leaksJson, leaksHidden, leaksAttr,
                        err ? err.UTF8String : "none", joined.UTF8String);
                failures++;
            }
        }

        /* Check 3: test_click_and_type_reach_frame */
        if (should_run_check(filter, "test_click_and_type_reach_frame")) {
            ran++;
            NSString *err = nil;
            BOOL okClick = NO;
            id btnLoc = selftest_eval_sync(wk, 1, "locate", "{\"text\":\"Answer B\",\"reveal\":true}", &err);
            if ([btnLoc isKindOfClass:[NSDictionary class]]) {
                double bx = ix + [btnLoc[@"x"] doubleValue] + [btnLoc[@"w"] doubleValue] * 0.5;
                double by = iy + [btnLoc[@"y"] doubleValue] + [btnLoc[@"h"] doubleValue] * 0.5;
                didactum_control_mouse((__bridge void *)wk, bx, by, 0);
                pump_runloop_ms(80);
                id out1 = selftest_eval_sync(wk, 1, "outline", "{}", &err);
                NSString *j1 = ([out1 isKindOfClass:[NSDictionary class]] &&
                                [out1[@"lines"] isKindOfClass:[NSArray class]])
                                   ? [out1[@"lines"] componentsJoinedByString:@"\n"]
                                   : @"";
                okClick = [j1 containsString:@"clicked:true"];
            }

            BOOL okType = NO;
            id inpLoc = selftest_eval_sync(wk, 1, "locate", "{\"text\":\"Type here\",\"reveal\":true}", &err);
            if ([inpLoc isKindOfClass:[NSDictionary class]]) {
                double tx = ix + [inpLoc[@"x"] doubleValue] + [inpLoc[@"w"] doubleValue] * 0.5;
                double ty = iy + [inpLoc[@"y"] doubleValue] + [inpLoc[@"h"] doubleValue] * 0.5;
                didactum_control_mouse((__bridge void *)wk, tx, ty, 0);
                pump_runloop_ms(40);
                didactum_control_text((__bridge void *)wk, "42");
                pump_runloop_ms(40);
                didactum_control_key((__bridge void *)wk, "Enter", 0);
                pump_runloop_ms(80);
                id out2 = selftest_eval_sync(wk, 1, "outline", "{}", &err);
                NSString *j2 = ([out2 isKindOfClass:[NSDictionary class]] &&
                                [out2[@"lines"] isKindOfClass:[NSArray class]])
                                   ? [out2[@"lines"] componentsJoinedByString:@"\n"]
                                   : @"";
                okType = [j2 containsString:@"typed:42:enter:true"];
            }

            BOOL okAge = didactum_control_real_input_age() >= 1.5;

            if (okClick && okType && okAge) {
                printf("ok test_click_and_type_reach_frame\n");
            } else {
                fprintf(stderr,
                        "FAIL test_click_and_type_reach_frame: okClick=%d okType=%d okAge=%d err=%s\n",
                        okClick, okType, okAge, err ? err.UTF8String : "none");
                failures++;
            }
        }

        /* Check 4: test_control_chrome_is_refused */
        if (should_run_check(filter, "test_control_chrome_is_refused")) {
            ran++;
            NSString *err = nil;
            id gChrome = selftest_eval_sync(wk, 0, "guard", "{\"x\":50,\"y\":15}", &err);
            id gExt = selftest_eval_sync(wk, 0, "guard", "{\"x\":150,\"y\":15}", &err);
            id gStage = selftest_eval_sync(wk, 0, "guard", "{\"x\":100,\"y\":200}", &err);

            BOOL okChrome = [gChrome isKindOfClass:[NSDictionary class]] &&
                            [gChrome[@"chrome"] boolValue] == YES;
            BOOL okExt = [gExt isKindOfClass:[NSDictionary class]] &&
                         [gExt[@"external"] boolValue] == YES;
            BOOL okStage = [gStage isKindOfClass:[NSDictionary class]] &&
                           [gStage[@"chrome"] boolValue] == NO &&
                           [gStage[@"external"] boolValue] == NO;

            if (okChrome && okExt && okStage) {
                printf("ok test_control_chrome_is_refused\n");
            } else {
                fprintf(stderr,
                        "FAIL test_control_chrome_is_refused: okChrome=%d okExt=%d okStage=%d err=%s\n",
                        okChrome, okExt, okStage, err ? err.UTF8String : "none");
                failures++;
            }
        }

        /* Check 5: test_keyboard_guard_catches_focused_external_and_chrome */
        if (should_run_check(filter, "test_keyboard_guard_catches_focused_external_and_chrome")) {
            ran++;
            NSString *err = nil;
            (void)selftest_eval_sync(wk, 0, "locate", "{\"text\":\"External\",\"focus\":true}", &err);
            pump_runloop_ms(30);
            id gAppExt = selftest_eval_sync(wk, 0, "guard", "{}", &err);
            BOOL okAppExt = [gAppExt isKindOfClass:[NSDictionary class]] &&
                            [gAppExt[@"external"] boolValue] == YES;

            (void)selftest_eval_sync(wk, 0, "locate", "{\"text\":\"Allow\",\"focus\":true}", &err);
            pump_runloop_ms(30);
            id gAppChrome = selftest_eval_sync(wk, 0, "guard", "{}", &err);
            BOOL okAppChrome = [gAppChrome isKindOfClass:[NSDictionary class]] &&
                               [gAppChrome[@"chrome"] boolValue] == YES;

            (void)selftest_eval_sync(wk, 1, "locate", "{\"text\":\"Lesson External\",\"focus\":true}", &err);
            pump_runloop_ms(30);
            id gLessonExt = selftest_eval_sync(wk, 1, "guard", "{}", &err);
            BOOL okLessonExt = [gLessonExt isKindOfClass:[NSDictionary class]] &&
                               [gLessonExt[@"external"] boolValue] == YES;

            (void)selftest_eval_sync(wk, 1, "locate", "{\"text\":\"Lesson Chrome\",\"focus\":true}", &err);
            pump_runloop_ms(30);
            id gLessonChrome = selftest_eval_sync(wk, 1, "guard", "{}", &err);
            BOOL okLessonChrome = [gLessonChrome isKindOfClass:[NSDictionary class]] &&
                                  [gLessonChrome[@"chrome"] boolValue] == YES;

            if (okAppExt && okAppChrome && okLessonExt && okLessonChrome) {
                printf("ok test_keyboard_guard_catches_focused_external_and_chrome\n");
            } else {
                fprintf(stderr,
                        "FAIL test_keyboard_guard_catches_focused_external_and_chrome: appExt=%d appChrome=%d lessonExt=%d lessonChrome=%d err=%s\n",
                        okAppExt, okAppChrome, okLessonExt, okLessonChrome,
                        err ? err.UTF8String : "none");
                failures++;
            }
        }

        /* Check 6: test_stage_covered_detects_overlay */
        if (should_run_check(filter, "test_stage_covered_detects_overlay")) {
            ran++;
            NSString *err = nil;
            id stBefore = selftest_eval_sync(wk, 0, "stage", "{}", &err);
            BOOL clearBefore = [stBefore isKindOfClass:[NSDictionary class]] &&
                               [stBefore[@"covered"] boolValue] == NO;

            __block BOOL shown = NO;
            [wk evaluateJavaScript:@"document.getElementById('stage-overlay').style.display='block'; true;"
                 completionHandler:^(id _Nullable res, NSError * _Nullable e) {
                     (void)res;
                     (void)e;
                     shown = YES;
                 }];
            NSDate *d1 = [NSDate dateWithTimeIntervalSinceNow:2.0];
            while (!shown && [d1 timeIntervalSinceNow] > 0) pump_runloop_ms(10);
            pump_runloop_ms(30);

            id stOver = selftest_eval_sync(wk, 0, "stage", "{}", &err);
            BOOL coveredOver = [stOver isKindOfClass:[NSDictionary class]] &&
                               [stOver[@"covered"] boolValue] == YES;

            __block BOOL hidden = NO;
            [wk evaluateJavaScript:@"document.getElementById('stage-overlay').style.display='none'; true;"
                 completionHandler:^(id _Nullable res, NSError * _Nullable e) {
                     (void)res;
                     (void)e;
                     hidden = YES;
                 }];
            NSDate *d2 = [NSDate dateWithTimeIntervalSinceNow:2.0];
            while (!hidden && [d2 timeIntervalSinceNow] > 0) pump_runloop_ms(10);
            pump_runloop_ms(30);

            id stAfter = selftest_eval_sync(wk, 0, "stage", "{}", &err);
            BOOL clearAfter = [stAfter isKindOfClass:[NSDictionary class]] &&
                              [stAfter[@"covered"] boolValue] == NO;

            if (clearBefore && coveredOver && clearAfter) {
                printf("ok test_stage_covered_detects_overlay\n");
            } else {
                fprintf(stderr,
                        "FAIL test_stage_covered_detects_overlay: clearBefore=%d coveredOver=%d clearAfter=%d err=%s\n",
                        clearBefore, coveredOver, clearAfter, err ? err.UTF8String : "none");
                failures++;
            }
        }

        /* Check 7: test_deck_frame_matches_without_fragment */
        if (should_run_check(filter, "test_deck_frame_matches_without_fragment")) {
            ran++;
            NSString *deckUrl = [NSString stringWithFormat:@"http://127.0.0.1:%u/deck.html?v=1",
                                                           (unsigned)srv.port];
            NSString *navJs = [NSString
                stringWithFormat:@"document.querySelector('section.stage iframe').src = '%@'; true;",
                                 deckUrl];
            __block BOOL navDone = NO;
            [wk evaluateJavaScript:navJs
                 completionHandler:^(id _Nullable res, NSError * _Nullable e) {
                     (void)res;
                     (void)e;
                     navDone = YES;
                 }];
            NSDate *nd = [NSDate dateWithTimeIntervalSinceNow:2.0];
            while (!navDone && [nd timeIntervalSinceNow] > 0) pump_runloop_ms(10);

            BOOL foundDeck = NO;
            BOOL sawFragment = NO;
            NSString *deckJoined = @"";
            NSString *lastErr = nil;
            NSDate *dl = [NSDate dateWithTimeIntervalSinceNow:5.0];
            while ([dl timeIntervalSinceNow] > 0) {
                pump_runloop_ms(30);
                NSString *stErr = nil;
                id st = selftest_eval_sync(wk, 0, "stage", "{}", &stErr);
                if ([st isKindOfClass:[NSDictionary class]] &&
                    [st[@"src"] isKindOfClass:[NSString class]] &&
                    [(NSString *)st[@"src"] isEqualToString:deckUrl]) {
                    NSString *oErr = nil;
                    id out = selftest_eval_sync(wk, 1, "outline", "{}", &oErr);
                    lastErr = oErr;
                    if ([out isKindOfClass:[NSDictionary class]] &&
                        [out[@"lines"] isKindOfClass:[NSArray class]]) {
                        deckJoined = [out[@"lines"] componentsJoinedByString:@"\n"];
                        if ([deckJoined containsString:@"Deck Slide One"] &&
                            [deckJoined containsString:@"#1"]) {
                            foundDeck = YES;
                            break;
                        }
                    }
                }
            }

            DidactumControlState *st = didactum_state_for_webview(wk, NO);
            for (DidactumControlFrameRecord *rec in st.frames) {
                if ([rec.href isEqualToString:[deckUrl stringByAppendingString:@"#1"]]) {
                    sawFragment = YES;
                    break;
                }
            }

            BOOL rejectsOtherPath = NO;
            BOOL rejectsOtherQuery = NO;
            BOOL rejectsOtherScheme = NO;
            BOOL rejectsOtherHost = NO;
            if (foundDeck && st != nil) {
                NSString *origExpected = st.expectedStageSrc;

                st.expectedStageSrc =
                    [NSString stringWithFormat:@"http://127.0.0.1:%u/other.html?v=1",
                                               (unsigned)srv.port];
                st.lessonFrame = nil;
                NSString *pathErr = nil;
                id pathOut = selftest_eval_sync(wk, 1, "outline", "{}", &pathErr);
                rejectsOtherPath = (pathOut == nil && pathErr != nil);

                st.expectedStageSrc =
                    [NSString stringWithFormat:@"http://127.0.0.1:%u/deck.html?v=2",
                                               (unsigned)srv.port];
                st.lessonFrame = nil;
                NSString *queryErr = nil;
                id queryOut = selftest_eval_sync(wk, 1, "outline", "{}", &queryErr);
                rejectsOtherQuery = (queryOut == nil && queryErr != nil);

                st.expectedStageSrc =
                    [NSString stringWithFormat:@"https://127.0.0.1:%u/deck.html?v=1",
                                               (unsigned)srv.port];
                st.lessonFrame = nil;
                rejectsOtherScheme = ([st resolveLessonFrame] == nil);

                st.expectedStageSrc =
                    [NSString stringWithFormat:@"http://localhost:%u/deck.html?v=1",
                                               (unsigned)srv.port];
                st.lessonFrame = nil;
                rejectsOtherHost = ([st resolveLessonFrame] == nil);

                st.expectedStageSrc = origExpected;
                (void)[st resolveLessonFrame];
            }

            if (foundDeck && sawFragment && rejectsOtherPath && rejectsOtherQuery &&
                rejectsOtherScheme && rejectsOtherHost) {
                printf("ok test_deck_frame_matches_without_fragment\n");
            } else {
                fprintf(stderr,
                        "FAIL test_deck_frame_matches_without_fragment: foundDeck=%d sawFragment=%d rejectsPath=%d rejectsQuery=%d rejectsScheme=%d rejectsHost=%d err=%s\noutline:\n%s\n",
                        foundDeck, sawFragment, rejectsOtherPath, rejectsOtherQuery,
                        rejectsOtherScheme, rejectsOtherHost,
                        lastErr ? lastErr.UTF8String : "none", deckJoined.UTF8String);
                failures++;
            }
        }

        /* Check 8: test_settle_completes_without_hitting_cap */
        if (should_run_check(filter, "test_settle_completes_without_hitting_cap")) {
            ran++;
            NSString *err0 = nil;
            double t0 = [NSProcessInfo processInfo].systemUptime;
            id r0 = selftest_eval_sync(wk, 0, "settle", "{\"quiet_ms\":150,\"cap_ms\":2000}", &err0);
            double ms0 = ([NSProcessInfo processInfo].systemUptime - t0) * 1000.0;

            NSString *err1 = nil;
            double t1 = [NSProcessInfo processInfo].systemUptime;
            id r1 = selftest_eval_sync(wk, 1, "settle", "{\"quiet_ms\":150,\"cap_ms\":2000}", &err1);
            double ms1 = ([NSProcessInfo processInfo].systemUptime - t1) * 1000.0;

            if (r0 != nil && err0 == nil && r1 != nil && err1 == nil && ms0 < 600.0 && ms1 < 600.0) {
                printf("ok test_settle_completes_without_hitting_cap (main=%.1fms frame=%.1fms)\n",
                       ms0, ms1);
            } else {
                fprintf(stderr,
                        "FAIL test_settle_completes_without_hitting_cap: ms0=%.1f err0=%s ms1=%.1f err1=%s\n",
                        ms0, err0 ? err0.UTF8String : "none", ms1, err1 ? err1.UTF8String : "none");
                failures++;
            }
        }

        [win orderOut:nil];
        [win setContentView:nil];
        [win close];
        selftest_http_stop(&srv);

        if (ran == 0) {
            fprintf(stderr, "FAIL selftest: no checks matched filter '%s'\n",
                    filter ? filter : "");
            return 1;
        }
        return failures == 0 ? 0 : 1;
    }
}
