/*
 * libass layout oracle.
 *
 * Usage: layout-oracle <ass-file> <fonts-manifest> <plan> <width> <height> <output>
 *
 * The manifest has one `<name>\t<file>` line per Matroska attachment; libass registers it with
 * ass_add_font() before the track is read. The plan has `<time-ms>\t<dialogue-ordinal>` lines and
 * the output has `<ordinal>\t<time>\t<x>\t<y>\t<w>\t<h>` or `NONE` for each request.
 *
 * Each request isolates one event (by temporarily zeroing every other event's duration) and
 * prints the union of the ASS_Image boxes the event produces. That is the ink box the Rust
 * layout is compared with.
 */
#define _POSIX_C_SOURCE 200809L
#include <ass/ass.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define MAX_LINE 16384

static int verbose;

static void message_cb(int level, const char *fmt, va_list args, void *data)
{
    (void)data;
    if (!verbose || level > 6)
        return;
    char line[MAX_LINE];
    vsnprintf(line, sizeof line, fmt, args);
    if (strstr(line, "fontselect:") || strstr(line, "Glyph") || strstr(line, "Using"))
        fprintf(stderr, "%s\n", line);
}

static unsigned char *read_file(const char *path, long *size)
{
    FILE *file = fopen(path, "rb");
    if (!file)
        return NULL;
    if (fseek(file, 0, SEEK_END) != 0) {
        fclose(file);
        return NULL;
    }
    long length = ftell(file);
    if (length < 0 || fseek(file, 0, SEEK_SET) != 0) {
        fclose(file);
        return NULL;
    }
    unsigned char *data = malloc((size_t)length + 1);
    if (!data) {
        fclose(file);
        return NULL;
    }
    if (fread(data, 1, (size_t)length, file) != (size_t)length) {
        free(data);
        fclose(file);
        return NULL;
    }
    fclose(file);
    data[length] = 0;
    *size = length;
    return data;
}

static char *trim(char *text)
{
    while (*text == ' ' || *text == '\t')
        text++;
    char *end = text + strlen(text);
    while (end > text && (end[-1] == '\n' || end[-1] == '\r' || end[-1] == ' ' || end[-1] == '\t'))
        *--end = 0;
    return text;
}

int main(int argc, char **argv)
{
    if (argc != 7) {
        fprintf(stderr,
                "usage: %s <ass-file> <fonts-manifest> <plan> <width> <height> <output>\n",
                argv[0]);
        return 2;
    }
    const char *ass_path = argv[1];
    const char *manifest_path = argv[2];
    const char *plan_path = argv[3];
    int width = atoi(argv[4]);
    int height = atoi(argv[5]);
    const char *output_path = argv[6];
    if (width <= 0 || height <= 0)
        return 2;

    verbose = getenv("ORACLE_VERBOSE") != NULL;
    ASS_Library *library = ass_library_init();
    if (!library)
        return 1;
    ass_set_message_cb(library, message_cb, NULL);
    ass_set_extract_fonts(library, 0);

    FILE *manifest = fopen(manifest_path, "r");
    if (!manifest) {
        ass_library_done(library);
        return 1;
    }
    char line[MAX_LINE];
    while (fgets(line, sizeof line, manifest)) {
        char *tab = strchr(line, '\t');
        if (!tab)
            continue;
        *tab = 0;
        char *name = trim(line);
        char *path = trim(tab + 1);
        long size = 0;
        unsigned char *data = read_file(path, &size);
        if (!data)
            continue;
        ass_add_font(library, name, (char *)data, (int)size);
        free(data);
    }
    fclose(manifest);

    ASS_Track *track = ass_read_file(library, (char *)ass_path, NULL);
    if (!track) {
        fprintf(stderr, "cannot read %s\n", ass_path);
        ass_library_done(library);
        return 1;
    }
    ASS_Renderer *renderer = ass_renderer_init(library);
    if (!renderer) {
        ass_free_track(track);
        ass_library_done(library);
        return 1;
    }
    ass_set_frame_size(renderer, width, height);
    ass_set_fonts(renderer, NULL, "sans-serif", 1, NULL, 0);

    FILE *plan = fopen(plan_path, "r");
    FILE *output = fopen(output_path, "w");
    if (!plan || !output) {
        if (plan) fclose(plan);
        if (output) fclose(output);
        ass_renderer_done(renderer);
        ass_free_track(track);
        ass_library_done(library);
        return 1;
    }

    long long *starts = calloc((size_t)track->n_events + 1, sizeof *starts);
    int *durations = calloc((size_t)track->n_events + 1, sizeof *durations);
    if (!starts || !durations) {
        fclose(plan);
        fclose(output);
        ass_renderer_done(renderer);
        ass_free_track(track);
        ass_library_done(library);
        return 1;
    }
    for (int i = 0; i < track->n_events; i++) {
        starts[i] = track->events[i].Start;
        durations[i] = track->events[i].Duration;
    }

    while (fgets(line, sizeof line, plan)) {
        long long time_ms = 0;
        int ordinal = 0;
        if (sscanf(line, "%lld\t%d", &time_ms, &ordinal) != 2)
            continue;
        if (ordinal < 0 || ordinal >= track->n_events)
            continue;
        // Isolate the requested event; libass ignores events whose duration is zero.
        for (int i = 0; i < track->n_events; i++) {
            track->events[i].Start = i == ordinal ? starts[i] : INT_MAX - 1;
            track->events[i].Duration = i == ordinal ? durations[i] : 0;
        }
        ASS_Image *images = ass_render_frame(renderer, track, time_ms, NULL);
        int x0 = INT_MAX, y0 = INT_MAX, x1 = INT_MIN, y1 = INT_MIN;
        int found = 0;
        for (ASS_Image *image = images; image; image = image->next) {
            if (image->w <= 0 || image->h <= 0)
                continue;
            if (verbose)
                fprintf(stderr, "image %d,%d %dx%d color=%08x\n", image->dst_x, image->dst_y,
                        image->w, image->h, image->color);
            int right = image->dst_x + image->w;
            int bottom = image->dst_y + image->h;
            if (image->dst_x < x0) x0 = image->dst_x;
            if (image->dst_y < y0) y0 = image->dst_y;
            if (right > x1) x1 = right;
            if (bottom > y1) y1 = bottom;
            found = 1;
        }
        if (found)
            fprintf(output, "%d\t%lld\t%d\t%d\t%d\t%d\n", ordinal, time_ms, x0, y0,
                    x1 - x0, y1 - y0);
        else
            fprintf(output, "%d\t%lld\tNONE\n", ordinal, time_ms);
    }

    free(starts);
    free(durations);
    fclose(plan);
    fclose(output);
    ass_renderer_done(renderer);
    ass_free_track(track);
    ass_library_done(library);
    return 0;
}
