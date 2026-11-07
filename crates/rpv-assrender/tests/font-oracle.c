/*
 * libass font-selection oracle for the ASS renderer tests.
 *
 * Usage: font-oracle <fonts-manifest> <plan> <output>
 *
 * The manifest lists font files (Matroska attachments and ASS [Fonts] data extracted by the
 * test). The plan has one `family<TAB>weight<TAB>italic<TAB>codepoint` request per line and the
 * output has `index<TAB>last-fontselect-line` (or NONE) for each request.
 *
 * libass has no public "select this font" call, so each request is rendered once with a fresh
 * renderer and the face it reports through its INFO log is compared with rpv-assrender.
 */
#define _POSIX_C_SOURCE 200809L
#include <ass/ass.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define MAX_LINE 8192

static char last_fontselect[MAX_LINE];

static void message_cb(int level, const char *fmt, va_list args, void *data)
{
    (void)level;
    (void)data;
    char line[MAX_LINE];
    vsnprintf(line, sizeof(line), fmt, args);
    if (strstr(line, "fontselect:") != NULL)
        snprintf(last_fontselect, sizeof(last_fontselect), "%s", line);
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

static int write_utf8(unsigned codepoint, char *out)
{
    if (codepoint < 0x80) {
        out[0] = (char)codepoint;
        return 1;
    }
    if (codepoint < 0x800) {
        out[0] = (char)(0xc0 | (codepoint >> 6));
        out[1] = (char)(0x80 | (codepoint & 0x3f));
        return 2;
    }
    if (codepoint < 0x10000) {
        out[0] = (char)(0xe0 | (codepoint >> 12));
        out[1] = (char)(0x80 | ((codepoint >> 6) & 0x3f));
        out[2] = (char)(0x80 | (codepoint & 0x3f));
        return 3;
    }
    out[0] = (char)(0xf0 | (codepoint >> 18));
    out[1] = (char)(0x80 | ((codepoint >> 12) & 0x3f));
    out[2] = (char)(0x80 | ((codepoint >> 6) & 0x3f));
    out[3] = (char)(0x80 | (codepoint & 0x3f));
    return 4;
}

int main(int argc, char **argv)
{
    if (argc != 4) {
        fprintf(stderr, "usage: %s <fonts-manifest> <plan> <output>\n", argv[0]);
        return 2;
    }

    FILE *manifest = fopen(argv[1], "r");
    if (!manifest) {
        fprintf(stderr, "cannot open manifest %s\n", argv[1]);
        return 2;
    }

    ASS_Library *library = ass_library_init();
    if (!library) {
        fprintf(stderr, "cannot initialize libass\n");
        return 2;
    }
    ass_set_message_cb(library, message_cb, NULL);

    char path[4096];
    int added = 0;
    while (fgets(path, sizeof(path), manifest)) {
        size_t length = strlen(path);
        while (length > 0 && (path[length - 1] == '\n' || path[length - 1] == '\r'))
            path[--length] = '\0';
        if (length == 0)
            continue;
        long size = 0;
        unsigned char *data = read_file(path, &size);
        if (!data)
            continue;
        ass_add_font(library, path, (const char *)data, (int)size);
        /* libass copies the font data; free it now so a large collection stays bounded. */
        free(data);
        added++;
    }
    fclose(manifest);
    if (added == 0) {
        fprintf(stderr, "no fonts could be added\n");
        ass_library_done(library);
        return 2;
    }

    FILE *plan = fopen(argv[2], "r");
    if (!plan) {
        fprintf(stderr, "cannot open plan %s\n", argv[2]);
        ass_library_done(library);
        return 2;
    }
    FILE *output = fopen(argv[3], "w");
    if (!output) {
        fprintf(stderr, "cannot open output %s\n", argv[3]);
        fclose(plan);
        ass_library_done(library);
        return 2;
    }

    char *line = NULL;
    size_t capacity = 0;
    int index = 0;
    while (getline(&line, &capacity, plan) >= 0) {
        size_t length = strlen(line);
        while (length > 0 && (line[length - 1] == '\n' || line[length - 1] == '\r'))
            line[--length] = '\0';
        if (length == 0)
            continue;

        char *fields[4] = {0};
        int count = 0;
        char *cursor = line;
        while (count < 4) {
            fields[count++] = cursor;
            char *tab = strchr(cursor, '\t');
            if (!tab)
                break;
            *tab = '\0';
            cursor = tab + 1;
        }
        if (count != 4) {
            fprintf(stderr, "bad plan line: %s\n", line);
            continue;
        }
        const char *family = fields[0];
        long weight = strtol(fields[1], NULL, 10);
        int italic = (int)strtol(fields[2], NULL, 10);
        unsigned codepoint = (unsigned)strtoul(fields[3], NULL, 10);
        const char *bold = weight == 700 ? "1" : weight == 400 ? "0" : fields[1];

        char text[16] = "A";
        if (codepoint >= 0x20 && codepoint != '{' && codepoint != '}' && codepoint != '\\' &&
            codepoint != 0x7f && codepoint != 0x2028 && codepoint != 0x2029) {
            int bytes = write_utf8(codepoint, text);
            text[bytes] = '\0';
        }

        char script[16384];
        int written = snprintf(
            script, sizeof(script),
            "[Script Info]\n"
            "ScriptType: v4.00+\n"
            "PlayResX: 640\n"
            "PlayResY: 360\n"
            "WrapStyle: 2\n"
            "\n"
            "[V4+ Styles]\n"
            "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, "
            "BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, "
            "BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n"
            "Style: Default,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,"
            "100,0,0,1,2,1,2,10,10,10,1\n"
            "\n"
            "[Events]\n"
            "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
            "Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\fn%s\\b%s\\i%d}%s\n",
            family, bold, italic, text);
        if (written < 0 || (size_t)written >= sizeof(script)) {
            fprintf(output, "%d\tNONE\n", index);
            index++;
            continue;
        }

        last_fontselect[0] = '\0';
        ASS_Renderer *renderer = ass_renderer_init(library);
        if (!renderer) {
            fprintf(output, "%d\tNONE\n", index);
            index++;
            continue;
        }
        ass_set_frame_size(renderer, 640, 360);
        ass_set_fonts(renderer, NULL, NULL, ASS_FONTPROVIDER_FONTCONFIG, NULL, 1);

        ASS_Track *track = ass_read_memory(library, script, strlen(script), NULL);
        if (track) {
            int detect = 0;
            ass_render_frame(renderer, track, 10, &detect);
            fprintf(output, "%d\t%s\n", index,
                    last_fontselect[0] ? last_fontselect : "NONE");
            ass_free_track(track);
        } else {
            fprintf(output, "%d\tNONE\n", index);
        }
        ass_renderer_done(renderer);
        index++;
    }

    free(line);
    fclose(plan);
    fclose(output);
    ass_library_done(library);
    return 0;
}
