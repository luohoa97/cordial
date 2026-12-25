// A virtual pointer that stays alive, for driving Cordial's own widgets in a
// nested compositor.
//
// `cordial_click` enters below the display server, so it never reaches a GTK
// widget. `wlrctl pointer` exits at once and the device is destroyed before the
// compositor acts (zero pixels changed under cage and sway), and a headless seat
// has no pointer for `swaymsg seat - cursor` to move. So: create the pointer,
// then block on stdin and keep it. One command per line:
//
//     move <x> <y>            absolute, in output coordinates
//     rel <dx> <dy>           relative motion, which is what a camera turn is
//     down|up|click [button]  button is left (default), right or middle
//     scroll <notches>        vertical wheel; negative scrolls up (zooms in)
//     quit
//
// Scroll reaches first person, the only state where the engine asks for the
// pointer itself. The right button matters because Cordial's pointer lock does
// not capture for a left drag, which sliders use.
//
// Prints "ok" per command so a caller can synchronise instead of sleeping.
#include <linux/input-event-codes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wayland-client.h>
#include "wlr-virtual-pointer-unstable-v1-client-protocol.h"

static struct zwlr_virtual_pointer_manager_v1 *mgr;
static struct wl_seat *seat;
static struct zwlr_virtual_pointer_v1 *ptr;
static unsigned width = 1280, height = 720, clock_ms;

static void global(void *d, struct wl_registry *r, uint32_t name,
                   const char *iface, uint32_t ver) {
    (void)d; (void)ver;
    if (!strcmp(iface, zwlr_virtual_pointer_manager_v1_interface.name))
        mgr = wl_registry_bind(r, name, &zwlr_virtual_pointer_manager_v1_interface, 1);
    else if (!strcmp(iface, wl_seat_interface.name))
        seat = wl_registry_bind(r, name, &wl_seat_interface, 1);
}
static void global_remove(void *d, struct wl_registry *r, uint32_t n) { (void)d; (void)r; (void)n; }
static const struct wl_registry_listener reg_l = { global, global_remove };

int main(int argc, char **argv) {
    if (argc > 2) { width = atoi(argv[1]); height = atoi(argv[2]); }
    struct wl_display *dpy = wl_display_connect(NULL);
    if (!dpy) { fprintf(stderr, "no display\n"); return 1; }
    struct wl_registry *reg = wl_display_get_registry(dpy);
    wl_registry_add_listener(reg, &reg_l, NULL);
    wl_display_roundtrip(dpy);
    if (!mgr) { fprintf(stderr, "compositor offers no zwlr_virtual_pointer_manager_v1\n"); return 2; }
    ptr = zwlr_virtual_pointer_manager_v1_create_virtual_pointer(mgr, seat);
    wl_display_roundtrip(dpy);
    fprintf(stderr, "ready %ux%u\n", width, height);
    fflush(stderr);

    char line[256];
    while (fgets(line, sizeof line, stdin)) {
        unsigned x, y;
        char which[16] = "";
        clock_ms += 16;
        int dx, dy;
        if (sscanf(line, "move %u %u", &x, &y) == 2) {
            zwlr_virtual_pointer_v1_motion_absolute(ptr, clock_ms, x, y, width, height);
            zwlr_virtual_pointer_v1_frame(ptr);
        } else if (sscanf(line, "rel %d %d", &dx, &dy) == 2) {
            // Relative, because absolute motion under a lock tells the
            // compositor nothing about how far the camera should turn.
            zwlr_virtual_pointer_v1_motion(ptr, clock_ms, wl_fixed_from_int(dx),
                                           wl_fixed_from_int(dy));
            zwlr_virtual_pointer_v1_frame(ptr);
        } else if (!strncmp(line, "down", 4) || !strncmp(line, "up", 2)
                   || !strncmp(line, "click", 5)) {
            // An unknown name is refused rather than quietly taken as left.
            // A test that meant to drag with the right button and silently
            // dragged with the left would pass against the wrong gesture.
            const char *arg = strpbrk(line, " \t");
            unsigned button = BTN_LEFT;
            if (arg && sscanf(arg, "%15s", which) == 1 && *which) {
                if (!strcmp(which, "right")) button = BTN_RIGHT;
                else if (!strcmp(which, "middle")) button = BTN_MIDDLE;
                else if (strcmp(which, "left")) {
                    printf("err unknown button %s\n", which); fflush(stdout);
                    continue;
                }
            }
            if (strncmp(line, "up", 2) != 0) {
                zwlr_virtual_pointer_v1_button(ptr, clock_ms, button,
                                               WL_POINTER_BUTTON_STATE_PRESSED);
                zwlr_virtual_pointer_v1_frame(ptr);
            }
            if (strncmp(line, "down", 4) != 0) {
                clock_ms += 16;
                zwlr_virtual_pointer_v1_button(ptr, clock_ms, button,
                                               WL_POINTER_BUTTON_STATE_RELEASED);
                zwlr_virtual_pointer_v1_frame(ptr);
            }
        } else if (!strncmp(line, "scroll", 6)) {
            int notches = 0;
            if (sscanf(line, "scroll %d", &notches) != 1 || notches == 0) {
                printf("err scroll <notches>\n"); fflush(stdout);
                continue;
            }
            // Both the discrete step and the continuous value, because clients
            // take one or the other and Roblox's is not documented here. 15 is
            // wl_pointer's conventional pixels-per-detent.
            int step = notches > 0 ? 1 : -1;
            for (int i = 0; i < (notches > 0 ? notches : -notches); i++) {
                zwlr_virtual_pointer_v1_axis_discrete(
                    ptr, clock_ms, WL_POINTER_AXIS_VERTICAL_SCROLL,
                    wl_fixed_from_int(step * 15), step);
                zwlr_virtual_pointer_v1_frame(ptr);
                clock_ms += 16;
            }
        } else if (!strncmp(line, "quit", 4)) {
            break;
        }
        wl_display_flush(dpy);
        wl_display_roundtrip(dpy);
        printf("ok\n"); fflush(stdout);
    }
    return 0;
}
