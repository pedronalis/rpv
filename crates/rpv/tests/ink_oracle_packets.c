/* Reuse the shared image serializer but feed Matroska ASS chunks verbatim. */
#define _POSIX_C_SOURCE 200809L
#include <ass/ass.h>
static ASS_Track *packet_track(ASS_Library *library, char *path, char *encoding);
#define ass_read_file packet_track
#include "../../rpv-assrender/tests/raster-oracle.c"
#undef ass_read_file

static int get_le(FILE *input, uint64_t *value, unsigned int size)
{
    *value = 0;
    for (unsigned int i = 0; i < size; i++) {
        int byte = fgetc(input);
        if (byte == EOF) return 0;
        *value |= (uint64_t)(unsigned char)byte << (i * 8);
    }
    return 1;
}
static ASS_Track *packet_track(ASS_Library *library, char *path, char *encoding)
{
    (void)encoding;
    long size = 0;
    unsigned char *header = read_file(path, &size);
    if (!header || size > 32 * 1024 * 1024) { free(header); return NULL; }
    ASS_Track *track = ass_new_track(library);
    if (!track) { free(header); return NULL; }
    ass_process_codec_private(track, (char *)header, (int)size);
    free(header);
    char *chunks_path = malloc(strlen(path) + 8);
    if (!chunks_path) { ass_free_track(track); return NULL; }
    sprintf(chunks_path, "%s.chunks", path);
    FILE *chunks = fopen(chunks_path, "rb");
    free(chunks_path);
    if (!chunks) { ass_free_track(track); return NULL; }
    uint64_t count;
    if (!get_le(chunks, &count, 4) || count > 1000000) goto invalid;
    for (uint64_t i = 0; i < count; i++) {
        uint64_t start, duration, length;
        if (!get_le(chunks, &start, 8) || !get_le(chunks, &duration, 8)
            || !get_le(chunks, &length, 4) || length > 32 * 1024 * 1024) goto invalid;
        char *data = malloc((size_t)length + 1);
        if (!data) goto invalid;
        if (fread(data, 1, (size_t)length, chunks) != length) { free(data); goto invalid; }
        data[length] = 0;
        ass_process_chunk(track, data, (int)length, (long long)start, (long long)duration);
        free(data);
    }
    fclose(chunks);
    return track;
invalid:
    fclose(chunks);
    ass_free_track(track);
    return NULL;
}
