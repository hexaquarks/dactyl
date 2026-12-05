// Run Ghostty's native renderer in an unattached view and save its composited pixels.
#import <Carbon/Carbon.h>
#import <Cocoa/Cocoa.h>
#import <CoreImage/CoreImage.h>
#import <IOSurface/IOSurface.h>
#import <QuartzCore/QuartzCore.h>

#include <poll.h>

#include "ghostty.h"

static const NSTimeInterval capture_poll_interval_seconds = 0.005;
static const float terminal_font_size_points = 15;

static void wakeup(void *context) {}
static bool action(ghostty_app_t app, ghostty_target_s target, ghostty_action_s action) {
    return false;
}
static bool read_clipboard(void *context, ghostty_clipboard_e clipboard, void *state) {
    return false;
}
static void confirm_clipboard(void *context, const char *value, void *state,
                              ghostty_clipboard_request_e request) {}
static void write_clipboard(void *context, ghostty_clipboard_e clipboard,
                            const ghostty_clipboard_content_s *values, size_t count, bool confirm) {}
static void close_surface(void *context, bool confirm) {}

static bool snapshot(NSView *view, CIContext *context, const char *path) {
    IOSurfaceRef frame = (__bridge IOSurfaceRef)view.layer.contents;
    if (!frame) {
        return false;
    }

    CIImage *image = [CIImage imageWithIOSurface:frame];
    NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
    CGColorSpaceRef colors = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    NSError *error = nil;
    bool saved = [context writePNGRepresentationOfImage:image
                                                  toURL:url
                                                 format:kCIFormatRGBA8
                                             colorSpace:colors
                                                options:@{}
                                                  error:&error];
    CGColorSpaceRelease(colors);
    if (error) {
        NSLog(@"%@", error);
    }

    return saved;
}

static bool send_key(ghostty_surface_t surface, const char *name) {
    const struct {
        const char *name;
        unsigned int code;
        const char *text;
        bool control;
    } keys[] = {
        {"ctrl-x", kVK_ANSI_X, "x", true},
        {"n", kVK_ANSI_N, "n", false},
        {"p", kVK_ANSI_P, "p", false},
        {"search", kVK_ANSI_Slash, "/", false},
        {"right", kVK_RightArrow, NULL, false},
        {"up", kVK_UpArrow, NULL, false},
        {"down", kVK_DownArrow, NULL, false},
        {"escape", kVK_Escape, NULL, false},
        {"enter", kVK_Return, "\r", false},
    };

    for (size_t index = 0; index < sizeof(keys) / sizeof(keys[0]); index++) {
        if (strcmp(name, keys[index].name)) {
            continue;
        }

        const char *text = keys[index].text;
        ghostty_input_key_s event = {
            .action = GHOSTTY_ACTION_PRESS,
            .mods = keys[index].control ? GHOSTTY_MODS_CTRL : GHOSTTY_MODS_NONE,
            .keycode = keys[index].code,
            .text = text,
            .unshifted_codepoint = text ? text[0] : 0,
        };
        ghostty_surface_key(surface, event);
        event.action = GHOSTTY_ACTION_RELEASE;
        ghostty_surface_key(surface, event);

        return true;
    }

    return false;
}

static void run_capture(ghostty_app_t app, ghostty_surface_t surface, NSView *view) {
    CIContext *context = [CIContext contextWithOptions:nil];
    setbuf(stdin, NULL);
    setbuf(stdout, NULL);
    puts("READY");

    char line[4096];
    while (true) {
        @autoreleasepool {
            ghostty_app_tick(app);
            NSDate *next_tick = [NSDate dateWithTimeIntervalSinceNow:capture_poll_interval_seconds];
            [[NSRunLoop currentRunLoop] runUntilDate:next_tick];

            struct pollfd input = {STDIN_FILENO, POLLIN, 0};
            if (poll(&input, 1, 0) <= 0) {
                continue;
            }
            if (!fgets(line, sizeof(line), stdin)) {
                break;
            }
            line[strcspn(line, "\n")] = 0;

            if (!strcmp(line, "exit")) {
                break;
            }
            if (!strncmp(line, "snapshot ", 9)) {
                puts(snapshot(view, context, line + 9) ? "OK" : "NO_FRAME");
            } else if (!strncmp(line, "text ", 5)) {
                const char *text = line + 5;
                ghostty_surface_text(surface, text, strlen(text));
                puts("OK");
            } else if (!strcmp(line, "size")) {
                ghostty_surface_size_s size = ghostty_surface_size(surface);
                printf("%ux%u cells, %ux%u pixels, %ux%u cell size\n",
                       size.columns, size.rows, size.width_px, size.height_px,
                       size.cell_width_px, size.cell_height_px);
            } else {
                puts(send_key(surface, line) ? "OK" : "UNKNOWN");
            }
        }
    }
}

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 5 || ghostty_init(1, argv) != 0) {
            fprintf(stderr, "Usage: ghostty-surface SHELL_COMMAND WIDTH HEIGHT CONFIG\n");
            return 1;
        }

        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];

        ghostty_config_t config = ghostty_config_new();
        ghostty_config_load_file(config, argv[4]);
        ghostty_config_finalize(config);
        ghostty_runtime_config_s runtime = {
            .wakeup_cb = wakeup,
            .action_cb = action,
            .read_clipboard_cb = read_clipboard,
            .confirm_read_clipboard_cb = confirm_clipboard,
            .write_clipboard_cb = write_clipboard,
            .close_surface_cb = close_surface,
        };
        ghostty_app_t app = ghostty_app_new(&runtime, config);
        if (!app) {
            return 1;
        }

        int width = atoi(argv[2]);
        int height = atoi(argv[3]);
        NSView *view = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, width, height)];
        ghostty_surface_config_s setup = ghostty_surface_config_new();
        setup.platform_tag = GHOSTTY_PLATFORM_MACOS;
        setup.platform.macos.nsview = (__bridge void *)view;
        setup.command = argv[1];
        setup.scale_factor = 1;
        setup.font_size = terminal_font_size_points;
        ghostty_surface_t surface = ghostty_surface_new(app, &setup);
        if (!surface) {
            return 1;
        }

        view.layer.frame = view.bounds;
        ghostty_surface_set_size(surface, width, height);
        ghostty_surface_set_focus(surface, true);
        ghostty_surface_set_occlusion(surface, true);
        run_capture(app, surface, view);

        ghostty_surface_free(surface);
        ghostty_app_free(app);
        ghostty_config_free(config);
    }

    return 0;
}
