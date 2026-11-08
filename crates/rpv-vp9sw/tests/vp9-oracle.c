/*
 * VP9 frame oracle: decode a file with libavcodec and print one MD5 per
 * displayed frame, over the visible samples of the decoded picture.
 *
 * This exists because the ffmpeg CLI muxers (framemd5/rawvideo) drop or
 * rescale frames when a VP9 stream changes coded size mid-stream (resize and
 * SVC vectors). libavcodec's decoder output is the actual reference.
 *
 * Build and run (the test does it):
 *   cc -O2 -o target/vp9-oracle tests/vp9-oracle.c \
 *      $(pkg-config --cflags --libs libavformat libavcodec libavutil)
 *   nice -n 19 target/vp9-oracle <file>
 */
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/cpu.h>
#include <libavutil/md5.h>
#include <libavutil/pixdesc.h>
#include <stdio.h>
#include <stdlib.h>

static void md5_frame(const AVFrame *frame, char out[33], int *w, int *h) {
  struct AVMD5 *ctx = av_md5_alloc();
  unsigned char digest[16];
  const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get(frame->format);
  int bytes;
  if (!ctx) {
    fprintf(stderr, "out of memory\n");
    exit(2);
  }
  if (!desc) {
    fprintf(stderr, "unknown pixel format\n");
    exit(2);
  }
  bytes = desc->comp[0].depth > 8 ? 2 : 1;
  av_md5_init(ctx);
  *w = frame->width;
  *h = frame->height;
  for (int plane = 0; plane < 3; plane++) {
    int pw = plane == 0 ? frame->width
                        : (frame->width + (1 << desc->log2_chroma_w) - 1) >>
                              desc->log2_chroma_w;
    int ph = plane == 0 ? frame->height
                        : (frame->height + (1 << desc->log2_chroma_h) - 1) >>
                              desc->log2_chroma_h;
    for (int y = 0; y < ph; y++)
      av_md5_update(ctx, frame->data[plane] + (ptrdiff_t)y * frame->linesize[plane],
                    pw * bytes);
  }
  av_md5_final(ctx, digest);
  av_free(ctx);
  for (int i = 0; i < 16; i++) sprintf(out + i * 2, "%02x", digest[i]);
  out[32] = 0;
}

int main(int argc, char **argv) {
  AVFormatContext *fmt = NULL;
  const AVCodec *codec;
  AVCodecContext *dec;
  AVPacket *packet;
  AVFrame *frame;
  int stream = -1;
  int ret;
  size_t count = 0;
  const char *max_env = getenv("RPV_CONFORMANCE_MAX");
  const size_t limit = max_env ? strtoull(max_env, NULL, 10) : (size_t)-1;
  if (!limit) return 2;

  if (argc != 2) {
    fprintf(stderr, "usage: %s <file>\n", argv[0]);
    return 2;
  }
  /*
   * Pin libavcodec to its C implementations. FFmpeg's x86 SIMD loop filter
   * disagrees with its own C path by four chroma samples on
   * vp91-2-04-yv444.webm (and the C path is the one that follows section
   * 8.8 of the VP9 specification), so a host-dependent oracle would make
   * conformance depend on the CPU. The reference framemd5 is therefore taken
   * from the C decoder.
   */
  av_force_cpu_flags(0);
  if (avformat_open_input(&fmt, argv[1], NULL, NULL) < 0) {
    fprintf(stderr, "cannot open %s\n", argv[1]);
    return 2;
  }
  if (avformat_find_stream_info(fmt, NULL) < 0) {
    fprintf(stderr, "cannot read stream info\n");
    return 2;
  }
  for (unsigned i = 0; i < fmt->nb_streams; i++)
    if (fmt->streams[i]->codecpar->codec_type == AVMEDIA_TYPE_VIDEO) {
      stream = (int)i;
      break;
    }
  if (stream < 0) {
    fprintf(stderr, "no video stream\n");
    return 2;
  }
  codec = avcodec_find_decoder(fmt->streams[stream]->codecpar->codec_id);
  if (!codec) {
    /* Nothing for the caller to compare; the software decoder reports it. */
    return 2;
  }
  dec = avcodec_alloc_context3(codec);
  if (!dec) return 2;
  avcodec_parameters_to_context(dec, fmt->streams[stream]->codecpar);
  dec->thread_count = 2;
  if (avcodec_open2(dec, codec, NULL) < 0) return 2;
  packet = av_packet_alloc();
  frame = av_frame_alloc();
  if (!packet || !frame) return 2;
  while ((ret = av_read_frame(fmt, packet)) >= 0) {
    if (packet->stream_index == stream) {
      ret = avcodec_send_packet(dec, packet);
      av_packet_unref(packet);
      if (ret < 0) continue; /* ffmpeg drops corrupt pictures too */
      while (avcodec_receive_frame(dec, frame) >= 0) {
        char hex[33];
        int w, h;
        md5_frame(frame, hex, &w, &h);
        printf("%d,%d,%s\n", w, h, hex);
        av_frame_unref(frame);
        if (++count >= limit) goto cleanup;
      }
    } else {
      av_packet_unref(packet);
    }
  }
  avcodec_send_packet(dec, NULL);
  while (avcodec_receive_frame(dec, frame) >= 0) {
    char hex[33];
    int w, h;
    md5_frame(frame, hex, &w, &h);
    printf("%d,%d,%s\n", w, h, hex);
    av_frame_unref(frame);
  }
cleanup:
  av_frame_free(&frame);
  av_packet_free(&packet);
  avcodec_free_context(&dec);
  avformat_close_input(&fmt);
  return 0;
}
