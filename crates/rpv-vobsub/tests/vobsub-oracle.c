/*
 * FFmpeg oracle for the rpv-vobsub tests.
 *
 * Opens a VobSub .idx (with its .sub) or a Matroska file, decodes every
 * dvd_subtitle stream in one demux pass with libavcodec's dvdsub decoder and
 * prints, per stream:
 *
 *   #STREAM <index> <timebase_num>/<timebase_den>
 *   D <pts_us> <num_rects> <start_ms> <end_ms>
 *   R <x> <y> <w> <h> <flags> <rgba_fnv1a64>
 *
 * The RGBA hash is FNV-1a 64 over the rect's pixels in row order, taking each
 * pixel's index through the palette the decoder produced.  Decoded packets
 * that carry no visible rect are not printed, matching what ffmpeg/ffprobe
 * report as subtitle frames.
 *
 * Build (also done by tests/fate_vobsub.rs):
 *   cc -O2 -o target/vobsub-oracle tests/vobsub-oracle.c \
 *      $(pkg-config --cflags --libs libavformat libavcodec libavutil)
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
    fprintf(out, "D %" PRId64 " %u %u %u\n", sub->pts, sub->num_rects,
            sub->start_display_time, sub->end_display_time);
    for (unsigned i = 0; i < sub->num_rects; i++) {
        const AVSubtitleRect *r = sub->rects[i];
        fprintf(out, "R %d %d %d %d %d %016" PRIx64 "\n", r->x, r->y, r->w,
                r->h, r->flags, rgba_hash(r));
    }
}

int main(int argc, char **argv)
{
    if (argc < 2) {
        fprintf(stderr, "usage: %s <file> [subtitle-stream-index ...]\n", argv[0]);
        return 2;
    }
    const char *path = argv[1];
    int wanted_count = argc - 2;

    AVFormatContext *fmt = NULL;
    if (avformat_open_input(&fmt, path, NULL, NULL) < 0)
        return 3;
    if (avformat_find_stream_info(fmt, NULL) < 0)
        return 3;

    int count = 0;
    int *wanted = calloc(fmt->nb_streams, sizeof(*wanted));
    AVCodecContext **ctx = calloc(fmt->nb_streams, sizeof(*ctx));
    FILE **out = calloc(fmt->nb_streams, sizeof(*out));
    char **text = calloc(fmt->nb_streams, sizeof(*text));
    size_t *text_len = calloc(fmt->nb_streams, sizeof(*text_len));
    if (!wanted || !ctx || !out || !text || !text_len)
        return 3;

    for (unsigned i = 0; i < fmt->nb_streams; i++) {
        int chosen = wanted_count == 0;
        for (int k = 0; k < wanted_count; k++)
            if (atoi(argv[k + 2]) == (int)i)
                chosen = 1;
        if (!chosen)
            continue;
        AVStream *st = fmt->streams[i];
        if (st->codecpar->codec_id != AV_CODEC_ID_DVD_SUBTITLE) {
            fprintf(stderr, "stream %u is not dvd_subtitle\n", i);
            continue;
        }
        const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
        if (!codec)
            return 3;
        ctx[count] = avcodec_alloc_context3(codec);
        if (!ctx[count] || avcodec_parameters_to_context(ctx[count], st->codecpar) < 0)
            return 3;
        ctx[count]->pkt_timebase = st->time_base;
        ctx[count]->thread_count = 2;
        if (avcodec_open2(ctx[count], codec, NULL) < 0)
            return 3;
        out[count] = open_memstream(&text[count], &text_len[count]);
        if (!out[count])
            return 3;
        wanted[count] = (int)i;
        count++;
    }
    if (count == 0) {
        fprintf(stderr, "no dvd_subtitle streams in %s\n", path);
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
        AVStream *st = fmt->streams[wanted[i]];
        printf("#STREAM %d %d/%d\n", wanted[i], st->time_base.num,
               st->time_base.den);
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
