/*
 * libass raster oracle.
 *
 * Usage: raster-oracle <ass-file> <fonts-manifest> <plan> <width> <height> <output>
 *
 * The manifest has one `<name>\t<file>` line per Matroska attachment. The plan has one
 * `<time-ms>` per line. For each requested instant the oracle renders the whole frame with
 * libass and writes, to a little-endian binary file:
 *
 *   "RPVR" u32 width u32 height
 *   repeat: i64 time, u64 render_ns, u32 image_count, then per image:
 *           i32 x, i32 y, u32 w, u32 h, u32 stride, u32 color, stride*h mask bytes
 *
 * That is the ASS_Image list verbatim, so the Rust side can composite it with libass's own
 * blending formula and compare pixels with its own image list.
 */
#define _POSIX_C_SOURCE 200809L
#include <ass/ass.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define MAX_LINE 16384

static void message_cb(int level, const char *fmt, va_list args, void *data)
{
    (void)level;
    (void)data;
    if (!getenv("ORACLE_VERBOSE"))
        return;
    char line[MAX_LINE];
    vsnprintf(line, sizeof line, fmt, args);
    if (strstr(line, "fontselect:"))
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

static int put_u32(FILE *out, uint32_t value)
{
    unsigned char bytes[4] = {
        (unsigned char)(value & 0xff),
        (unsigned char)((value >> 8) & 0xff),
        (unsigned char)((value >> 16) & 0xff),
        (unsigned char)((value >> 24) & 0xff),
    };
    return fwrite(bytes, 1, 4, out) == 4;
}

static int put_i32(FILE *out, int32_t value)
{
    return put_u32(out, (uint32_t)value);
}

static int put_u64(FILE *out, uint64_t value)
{
    for (int i = 0; i < 8; i++) {
        unsigned char byte = (unsigned char)((value >> (8 * i)) & 0xff);
        if (fwrite(&byte, 1, 1, out) != 1)
            return 0;
    }
    return 1;
}

static uint64_t now_ns(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000u + (uint64_t)ts.tv_nsec;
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

    ASS_Library *library = ass_library_init();
    if (!library)
        return 1;
    ass_set_message_cb(library, message_cb, NULL);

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
        (void)name;
        ass_add_font(library, path, (char *)data, (int)size);
        free(data);
    }
    fclose(manifest);

    ASS_Renderer *renderer = ass_renderer_init(library);
    if (!renderer) {
        ass_library_done(library);
        return 1;
    }
    ass_set_frame_size(renderer, width, height);
    ass_set_fonts(renderer, NULL, NULL, ASS_FONTPROVIDER_FONTCONFIG, NULL, 1);
    ASS_Track *track = ass_read_file(library, (char *)ass_path, NULL);
    if (!track) {
        fprintf(stderr, "cannot read %s\n", ass_path);
        ass_renderer_done(renderer);
        ass_library_done(library);
        return 1;
    }

    FILE *plan = fopen(plan_path, "r");
    FILE *output = fopen(output_path, "wb");
    if (!plan || !output) {
        if (plan) fclose(plan);
        if (output) fclose(output);
        ass_renderer_done(renderer);
        ass_free_track(track);
        ass_library_done(library);
        return 1;
    }
    fwrite("RPVR", 1, 4, output);
    put_u32(output, (uint32_t)width);
    put_u32(output, (uint32_t)height);

    while (fgets(line, sizeof line, plan)) {
        long long time_ms = 0;
        if (sscanf(line, "%lld", &time_ms) != 1)
            continue;
        uint64_t started = now_ns();
        ASS_Image *images = ass_render_frame(renderer, track, time_ms, NULL);
        uint64_t elapsed = now_ns() - started;
        uint32_t count = 0;
        for (ASS_Image *image = images; image; image = image->next) {
            if (image->w > 0 && image->h > 0 && image->bitmap)
                count++;
        }
        put_u64(output, (uint64_t)time_ms);
        put_u64(output, elapsed);
        put_u32(output, count);
        for (ASS_Image *image = images; image; image = image->next) {
            if (image->w <= 0 || image->h <= 0 || !image->bitmap)
                continue;
            put_i32(output, image->dst_x);
            put_i32(output, image->dst_y);
            put_u32(output, image->w);
            put_u32(output, image->h);
            put_u32(output, image->w);
            put_u32(output, image->color);
            /* libass guarantees only w bytes in the final row, not stride bytes. */
            for (int row = 0; row < image->h; row++)
                fwrite(image->bitmap + (size_t)row * image->stride, 1, (size_t)image->w, output);
        }
    }

    fclose(plan);
    fclose(output);
    ass_renderer_done(renderer);
    ass_free_track(track);
    ass_library_done(library);
    return 0;
}
