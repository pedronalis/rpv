/*
 * libavcodec oracle for a free-format MPEG audio stream (bitrate index zero).
 *
 * FFmpeg's command line demuxer rejects free-format MPEG audio and its decoder rejects a
 * header with bitrate index zero, so this helper splits the file into frames itself, rewrites
 * only the four bitrate bits to a valid maximum index (which does not change Layer III side
 * information), and sends exactly one frame per packet to the float MPEG audio decoder.
 *
 * Build:
 *   cc -O2 -o target/mpa-free-oracle tests/mpa-free-oracle.c \
 *      $(pkg-config --cflags --libs libavcodec libavutil)
 * Run:
 *   target/mpa-free-oracle <input.bit> <output.f32>
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavutil/frame.h>

static int same_header(uint32_t a, uint32_t b)
{
    return ((a >> 19) & 3) == ((b >> 19) & 3) &&
           ((a >> 17) & 3) == ((b >> 17) & 3) &&
           ((a >> 10) & 3) == ((b >> 10) & 3) &&
           ((a >> 6) & 3) == ((b >> 6) & 3) &&
           ((a >> 4) & 3) == ((b >> 4) & 3);
}

static int next_header(const uint8_t *data, int len, int from, uint32_t header)
{
    for (int i = from; i + 4 <= len && i < from + 8192; i++) {
        uint32_t word = ((uint32_t)data[i] << 24) | ((uint32_t)data[i + 1] << 16) |
                        ((uint32_t)data[i + 2] << 8) | data[i + 3];
        if ((word >> 21) == 0x7ff && same_header(word, header))
            return i;
    }
    return -1;
}

int main(int argc, char **argv)
{
    if (argc != 3) {
        fprintf(stderr, "usage: %s <input.bit> <output.f32>\n", argv[0]);
        return 2;
    }
    FILE *in = fopen(argv[1], "rb");
    if (!in)
        return 3;
    fseek(in, 0, SEEK_END);
    long length = ftell(in);
    fseek(in, 0, SEEK_SET);
    uint8_t *data = malloc((size_t)length);
    if (!data || fread(data, 1, (size_t)length, in) != (size_t)length)
        return 3;
    fclose(in);

    const AVCodec *codec = avcodec_find_decoder_by_name("mp3float");
    if (!codec)
        codec = avcodec_find_decoder(AV_CODEC_ID_MP3);
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx)
        return 3;
    ctx->thread_count = 1;
    if (avcodec_open2(ctx, codec, NULL) < 0)
        return 3;

    FILE *out = fopen(argv[2], "wb");
    if (!out)
        return 3;
    AVPacket *packet = av_packet_alloc();
    AVFrame *frame = av_frame_alloc();
    int offset = 0;
    int frames = 0;
    while (offset + 4 <= length) {
        uint32_t header = ((uint32_t)data[offset] << 24) | ((uint32_t)data[offset + 1] << 16) |
                          ((uint32_t)data[offset + 2] << 8) | data[offset + 3];
        if ((header >> 21) != 0x7ff) {
            offset++;
            continue;
        }
        int size = next_header(data, (int)length, offset + 4, header);
        if (size < 0)
            size = (int)length - offset;
        else
            size -= offset;
        if (size <= 4)
            break;
        uint8_t *frame_data = av_malloc((size_t)size + AV_INPUT_BUFFER_PADDING_SIZE);
        memcpy(frame_data, data + offset, (size_t)size);
        memset(frame_data + size, 0, AV_INPUT_BUFFER_PADDING_SIZE);
        /* 320 kbit/s index: the reference decoder only needs a valid, large enough frame
         * size; the audio payload and its side information are untouched. */
        frame_data[2] = (uint8_t)((frame_data[2] & 0x0f) | 0xe0);
        av_packet_unref(packet);
        packet->data = frame_data;
        packet->size = size;
        packet->pts = AV_NOPTS_VALUE;
        if (avcodec_send_packet(ctx, packet) < 0)
            return 4;
        while (avcodec_receive_frame(ctx, frame) >= 0) {
            int channels = frame->ch_layout.nb_channels;
            int samples = frame->nb_samples;
            for (int i = 0; i < samples; i++) {
                for (int ch = 0; ch < channels; ch++) {
                    if (frame->format == AV_SAMPLE_FMT_FLTP)
                        fwrite((float *)frame->extended_data[ch] + i, sizeof(float), 1, out);
                    else if (frame->format == AV_SAMPLE_FMT_FLT)
                        fwrite((float *)frame->extended_data[0] + i * channels + ch,
                               sizeof(float), 1, out);
                    else
                        return 4;
                }
            }
            frames++;
            av_frame_unref(frame);
        }
        av_free(frame_data);
        offset += size;
    }
    fprintf(stderr, "decoded %d frames\n", frames);
    fclose(out);
    av_packet_free(&packet);
    av_frame_free(&frame);
    avcodec_free_context(&ctx);
    free(data);
    return 0;
}
