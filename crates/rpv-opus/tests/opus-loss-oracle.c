#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <opus.h>

int main(int argc, char **argv) {
    if (argc < 6) { fprintf(stderr, "usage: %s packets channels drop-spec plc|fec out.f32\n", argv[0]); return 2; }
    FILE *f = fopen(argv[1], "rb"); if (!f) { perror("open"); return 1; }
    int channels = atoi(argv[2]);
    const char *spec = argv[3];
    int fec = strcmp(argv[4], "fec") == 0;
    FILE *out = fopen(argv[5], "wb"); if (!out) { perror("out"); return 1; }
    int err = 0;
    OpusDecoder *dec = opus_decoder_create(48000, channels, &err);
    if (err) { fprintf(stderr, "create %d\n", err); return 1; }
    uint8_t *data[4096]; int len[4096]; int count = 0;
    while (count < 4096) {
        uint8_t hdr[4]; if (fread(hdr, 1, 4, f) != 4) break;
        unsigned n = ((unsigned)hdr[0]<<24)|((unsigned)hdr[1]<<16)|((unsigned)hdr[2]<<8)|hdr[3];
        uint8_t *p = malloc(n ? n : 1); if (n && fread(p, 1, n, f) != n) { fprintf(stderr, "short packet\n"); return 1; }
        data[count] = p; len[count] = n; count++;
    }
    int *lost = calloc(count, sizeof(int));
    {
        char *copy = strdup(spec); char *tok = strtok(copy, ",");
        while (tok) { int i = atoi(tok); if (i >= 0 && i < count) lost[i] = 1; tok = strtok(NULL, ","); }
    }
    float pcm[5760 * 2];
    int produced = 0;
    for (int i = 0; i < count; i++) {
        if (lost[i]) {
            if (fec) continue; /* handled by the next packet */
            int n = opus_decode_float(dec, NULL, 0, pcm, opus_packet_get_nb_samples(data[i], len[i], 48000), 0);
            if (n < 0) { fprintf(stderr, "plc %d: %d\n", i, n); return 1; }
            fwrite(pcm, sizeof(float), (size_t)n * channels, out);
            produced += n;
            continue;
        }
        if (fec && i > 0 && lost[i-1]) {
            int n = opus_decode_float(dec, data[i], len[i], pcm, opus_packet_get_nb_samples(data[i-1], len[i-1], 48000), 1);
            if (n < 0) { fprintf(stderr, "fec %d: %d\n", i, n); return 1; }
            fwrite(pcm, sizeof(float), (size_t)n * channels, out);
            produced += n;
        }
        int n = opus_decode_float(dec, data[i], len[i], pcm, 5760, 0);
        if (n < 0) { fprintf(stderr, "decode %d: %d\n", i, n); return 1; }
        fwrite(pcm, sizeof(float), (size_t)n * channels, out);
        produced += n;
    }
    fprintf(stderr, "packets %d lost %s produced %d samples/ch\n", count, spec, produced);
    return 0;
}
