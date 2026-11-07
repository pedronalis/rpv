/*
 * FFmpeg oracle for the rpv-pgs real-movie test.
 *
 * Decodes one or more subtitle streams of a media file in a single demux pass
 * with libavcodec's pgssub decoder and prints, per stream:
 *
 *   #STREAM <index>
 *   D <pts_us> <num_rects>
 *   R <x> <y> <w> <h> <flags> <rgba_fnv1a64>
 *
 * The hash is FNV-1a 64 over the RGBA bytes of the rect (row by row), using the
 * palette exactly as the decoder produced it.  Empty display sets (a clear)
 * print a D line with zero rects.  Cropping is not applied by FFmpeg (see the
 * TODO in libavcodec/pgssubdec.c), so rects are always the full object.
 *
 * Build (also done by tests/pgs_movies.rs):
 *   cc -O2 -o target/pgs-oracle tests/pgs-oracle.c \
 *      $(pkg-config --cflags --libs libavformat libavcodec libavutil)
 * Run:
 *   nice -n 10 target/pgs-oracle <file> <stream-index> [more indices...]
 */
#define _GNU_SOURCE
#include <inttypes.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>

static uint64_t rgba_hash(const AVSubtitleRect *rect)
{
    uint64_t h = 14695981039346656037ULL;
    const uint32_t *palette = (const uint32_t *)rect->data[1];
    if (!palette || !rect->data[0])
        return h;
    for (int y = 0; y < rect->h; y++) {
        const uint8_t *row = rect->data[0] + (ptrdiff_t)y * rect->linesize[0];
        for (int x = 0; x < rect->w; x++) {
            uint32_t c = palette[row[x]];
            uint8_t rgba[4] = { (uint8_t)(c >> 16), (uint8_t)(c >> 8),
                                (uint8_t)c, (uint8_t)(c >> 24) };
            for (int i = 0; i < 4; i++) {
                h ^= rgba[i];
                h *= 1099511628211ULL;
            }
        }
    }
    return h;
}

static void print_subtitle(FILE *out, const AVSubtitle *sub)
{
    fprintf(out, "D %" PRId64 " %u\n", sub->pts, sub->num_rects);
    for (unsigned i = 0; i < sub->num_rects; i++) {
        const AVSubtitleRect *r = sub->rects[i];
        fprintf(out, "R %d %d %d %d %d %016" PRIx64 "\n", r->x, r->y, r->w,
                r->h, r->flags, rgba_hash(r));
    }
}

int main(int argc, char **argv)
{
    if (argc < 3) {
        fprintf(stderr, "usage: %s <file> <subtitle-stream-index> [...]\n", argv[0]);
        return 2;
    }
    const char *path = argv[1];
    int count = argc - 2;

    AVFormatContext *fmt = NULL;
    if (avformat_open_input(&fmt, path, NULL, NULL) < 0)
        return 3;
    if (avformat_find_stream_info(fmt, NULL) < 0)
        return 3;

    AVCodecContext **ctx = calloc((size_t)count, sizeof(*ctx));
    FILE **out = calloc((size_t)count, sizeof(*out));
    char **text = calloc((size_t)count, sizeof(*text));
    size_t *text_len = calloc((size_t)count, sizeof(*text_len));
    int *wanted = calloc((size_t)count, sizeof(*wanted));
    if (!ctx || !out || !text || !text_len || !wanted)
        return 3;

    for (int i = 0; i < count; i++) {
        wanted[i] = atoi(argv[i + 2]);
        if (wanted[i] < 0 || wanted[i] >= (int)fmt->nb_streams)
            return 3;
        AVStream *st = fmt->streams[wanted[i]];
        if (st->codecpar->codec_type != AVMEDIA_TYPE_SUBTITLE ||
            st->codecpar->codec_id != AV_CODEC_ID_HDMV_PGS_SUBTITLE) {
            fprintf(stderr, "stream %d is not hdmv_pgs_subtitle\n", wanted[i]);
            return 3;
        }
        const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
        if (!codec)
            return 3;
        ctx[i] = avcodec_alloc_context3(codec);
        if (!ctx[i] || avcodec_parameters_to_context(ctx[i], st->codecpar) < 0)
            return 3;
        ctx[i]->pkt_timebase = st->time_base;
        ctx[i]->thread_count = 4;
        if (avcodec_open2(ctx[i], codec, NULL) < 0)
            return 3;
        out[i] = open_memstream(&text[i], &text_len[i]);
        if (!out[i])
            return 3;
    }

    AVPacket *pkt = av_packet_alloc();
    AVSubtitle sub;
    for (;;) {
        int index = -1;
        if (av_read_frame(fmt, pkt) < 0)
            break;
        for (int i = 0; i < count; i++)
            if (pkt->stream_index == wanted[i])
                index = i;
        if (index >= 0) {
            int got = 0;
            int ret = avcodec_decode_subtitle2(ctx[index], &sub, &got, pkt);
            if (got) {
                print_subtitle(out[index], &sub);
                avsubtitle_free(&sub);
            }
            if (ret < 0) {
                fprintf(stderr, "decode error %d on stream %d\n", ret,
                        pkt->stream_index);
                return 4;
            }
        }
        av_packet_unref(pkt);
    }

    for (int i = 0; i < count; i++) {
        AVPacket empty = { 0 };
        empty.data = NULL;
        empty.size = 0;
        empty.pts = AV_NOPTS_VALUE;
        int got = 0;
        avcodec_decode_subtitle2(ctx[i], &sub, &got, &empty);
        if (got) {
            print_subtitle(out[i], &sub);
            avsubtitle_free(&sub);
        }
        fclose(out[i]);
    }

    for (int i = 0; i < count; i++) {
        printf("#STREAM %d\n", wanted[i]);
        fwrite(text[i], 1, text_len[i], stdout);
        free(text[i]);
        avcodec_free_context(&ctx[i]);
    }
    free(pkt);
    free(ctx);
    free(out);
    free(text);
    free(text_len);
    free(wanted);
    avformat_close_input(&fmt);
    return 0;
}
