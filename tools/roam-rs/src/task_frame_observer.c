#include <stddef.h>
#include <stdlib.h>
#include <unistd.h>

static unsigned allocated_frames;
static unsigned freed_frames;
static unsigned failed_frames;

void roam_task_emit(int byte) {
    unsigned char event = (unsigned char)byte;
    if (write(1, &event, 1) != 1) abort();
}

void roam_task_mark(int kind) {
    if (kind == 1) {
        static const char event[] = "frame:allocated\n";
        ++allocated_frames;
        if (write(2, event, sizeof event - 1) != (ssize_t)(sizeof event - 1)) abort();
    } else if (kind == 2) {
        static const char event[] = "frame:freed\n";
        ++freed_frames;
        if (write(2, event, sizeof event - 1) != (ssize_t)(sizeof event - 1)) abort();
    } else if (kind == 3) {
        static const char event[] = "frame:allocation-failed\n";
        ++failed_frames;
        if (write(2, event, sizeof event - 1) != (ssize_t)(sizeof event - 1)) abort();
    } else {
        abort();
    }
}

__attribute__((destructor)) static void verify_frame(void) {
    if (FAIL_FRAME) {
        if (failed_frames != 1 || allocated_frames != 0 || freed_frames != 0) abort();
    } else {
        if (allocated_frames != 1 || freed_frames != 1 || failed_frames != 0) abort();
    }
}
