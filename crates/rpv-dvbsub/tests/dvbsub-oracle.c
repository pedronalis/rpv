/*
 * FFmpeg oracle for the rpv-dvbsub tests.
 *
 * Modes:
 *
 *   dvbsub-oracle <file> <stream-index> [more indices...]
 *       Decodes every requested DVB subtitle stream in one demux pass and
 *       prints, per stream:
 *
 *         #STREAM <index>
 *         D <pts_us> <num_rects>
 *         R <x> <y> <w> <h> <flags> <rgba_fnv1a64>
 *
 *       The hash is FNV-1a 64 over the RGBA bytes of the rect (row by row),
 *       using the palette exactly as libavcodec's dvbsub decoder produced it.
 *
 *   dvbsub-oracle --dump <file> <stream-index>
 *       Prints the demuxed packets so a Rust decoder can consume the very
 *       same payloads and PTS values:
 *
 *         #EXTRADATA <hex>
 *         P <pts_us> <size> <hex>
 *
 *   dvbsub-oracle --raw <packets.bin> <composition-page> <ancillary-page>
 *       Reads packets framed as big-endian u32 size, big-endian i64 pts_us
 *       and size bytes, feeds them to the decoder with a 1/1000000 time base
 *       and prints the same D/R lines. Used by the synthetic comparison.
 *
 * Build (also done by tests/dvbsub_fate.rs):
 *   cc -O2 -o target/dvbsub-oracle tests/dvbsub-oracle.c \
 *      $(pkg-config --cflags --libs libavformat libavcodec libavutil)
 */
#define _GNU_SOURCE
#include <inttypes.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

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

static int open_stream(AVFormatContext *fmt, int index, AVCodecContext **out)
{
    if (index < 0 || index >= (int)fmt->nb_streams)
        return -1;
    AVStream *st = fmt->streams[index];
    if (st->codecpar->codec_type != AVMEDIA_TYPE_SUBTITLE ||
        st->codecpar->codec_id != AV_CODEC_ID_DVB_SUBTITLE) {
        fprintf(stderr, "stream %d is not dvb_subtitle\n", index);
        return -1;
    }
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec)
        return -1;
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx || avcodec_parameters_to_context(ctx, st->codecpar) < 0)
        return -1;
    ctx->pkt_timebase = st->time_base;
    ctx->thread_count = 4;
    if (avcodec_open2(ctx, codec, NULL) < 0) {
        avcodec_free_context(&ctx);
        return -1;
    }
    *out = ctx;
    return 0;
}

static int dump_mode(const char *path, int wanted)
{
    AVFormatContext *fmt = NULL;
    if (avformat_open_input(&fmt, path, NULL, NULL) < 0)
        return 3;
    if (avformat_find_stream_info(fmt, NULL) < 0)
        return 3;
    AVStream *st = fmt->streams[wanted];
    fprintf(stdout, "#EXTRADATA ");
    for (int i = 0; i < st->codecpar->extradata_size; i++)
        fprintf(stdout, "%02x", st->codecpar->extradata[i]);
    fprintf(stdout, "\n");

    AVPacket *pkt = av_packet_alloc();
    while (av_read_frame(fmt, pkt) >= 0) {
        if (pkt->stream_index == wanted) {
            int64_t pts = AV_NOPTS_VALUE;
            if (pkt->pts != AV_NOPTS_VALUE)
                pts = av_rescale_q(pkt->pts, st->time_base, AV_TIME_BASE_Q);
            fprintf(stdout, "P %" PRId64 " %d ", pts, pkt->size);
            for (int i = 0; i < pkt->size; i++)
                fprintf(stdout, "%02x", pkt->data[i]);
            fprintf(stdout, "\n");
        }
        av_packet_unref(pkt);
    }
    av_packet_free(&pkt);
    avformat_close_input(&fmt);
    return 0;
}

static int raw_mode(const char *path, int composition, int ancillary)
{
    const AVCodec *codec = avcodec_find_decoder(AV_CODEC_ID_DVB_SUBTITLE);
    if (!codec)
        return 3;
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx)
        return 3;
    uint8_t *extradata = av_mallocz(5 + AV_INPUT_BUFFER_PADDING_SIZE);
    if (!extradata)
        return 3;
    extradata[0] = (uint8_t)(composition >> 8);
    extradata[1] = (uint8_t)composition;
    extradata[2] = (uint8_t)(ancillary >> 8);
    extradata[3] = (uint8_t)ancillary;
    ctx->extradata = extradata;
    ctx->extradata_size = 5;
    ctx->pkt_timebase = (AVRational){ 1, 1000000 };
    if (avcodec_open2(ctx, codec, NULL) < 0)
        return 3;

    FILE *in = fopen(path, "rb");
    if (!in)
        return 3;
    AVPacket *pkt = av_packet_alloc();
    for (;;) {
        uint8_t header[12];
        if (fread(header, 1, sizeof(header), in) != sizeof(header))
            break;
        uint32_t size = ((uint32_t)header[0] << 24) | ((uint32_t)header[1] << 16) |
                        ((uint32_t)header[2] << 8) | header[3];
        int64_t pts = 0;
        for (int i = 0; i < 8; i++)
            pts = (pts << 8) | header[4 + i];
        uint8_t *data = av_malloc(size + AV_INPUT_BUFFER_PADDING_SIZE);
        if (!data || fread(data, 1, size, in) != size) {
            av_free(data);
            break;
        }
        av_packet_unref(pkt);
        pkt->data = data;
        pkt->size = (int)size;
        pkt->pts = pts;
        pkt->dts = pts;
        int got = 0;
        AVSubtitle sub;
        int ret = avcodec_decode_subtitle2(ctx, &sub, &got, pkt);
        if (ret < 0) {
            fprintf(stdout, "E %d\n", ret);
        } else if (got) {
            print_subtitle(stdout, &sub);
            avsubtitle_free(&sub);
        }
        av_packet_unref(pkt);
    }
    av_packet_free(&pkt);
    fclose(in);
    avcodec_free_context(&ctx);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc == 4 && !strcmp(argv[1], "--dump"))
        return dump_mode(argv[2], atoi(argv[3]));
    if (argc == 5 && !strcmp(argv[1], "--raw"))
        return raw_mode(argv[2], atoi(argv[3]), atoi(argv[4]));
    if (argc < 3) {
        fprintf(stderr,
                "usage: %s <file> <subtitle-stream-index> [...]\n"
                "       %s --dump <file> <stream-index>\n"
                "       %s --raw <packets.bin> <composition> <ancillary>\n",
                argv[0], argv[0], argv[0]);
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
        if (open_stream(fmt, wanted[i], &ctx[i]) < 0)
            return 3;
        out[i] = open_memstream(&text[i], &text_len[i]);
        if (!out[i])
            return 3;
    }

    AVPacket *pkt = av_packet_alloc();
    for (;;) {
        int index = -1;
        if (av_read_frame(fmt, pkt) < 0)
            break;
        for (int i = 0; i < count; i++)
            if (pkt->stream_index == wanted[i])
                index = i;
        if (index >= 0) {
            int got = 0;
            AVSubtitle sub;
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
        fclose(out[i]);
        printf("#STREAM %d\n", wanted[i]);
        fwrite(text[i], 1, text_len[i], stdout);
        free(text[i]);
        avcodec_free_context(&ctx[i]);
    }
    av_packet_free(&pkt);
    free(ctx);
    free(out);
    free(text);
    free(text_len);
    free(wanted);
    avformat_close_input(&fmt);
    return 0;
}
