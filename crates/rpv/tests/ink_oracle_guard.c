/* Exercise the oracle's actual output path with an unpadded final mask row. */
#define _POSIX_C_SOURCE 200809L
#include <ass/ass.h>
static ASS_Image *short_final_row(ASS_Renderer *renderer, ASS_Track *track,
                                  long long now, int *changed);
#define ass_render_frame short_final_row
#define main file_oracle_main
#include "../../rpv-assrender/tests/raster-oracle.c"
#undef main
#undef ass_render_frame

static unsigned char *short_mask;
static ASS_Image *short_final_row(ASS_Renderer *renderer, ASS_Track *track,
                                  long long now, int *changed)
{
    (void)renderer; (void)track; (void)now; (void)changed;
    static ASS_Image image;
    image.w = 1; image.h = 2; image.stride = 8;
    image.bitmap = short_mask; image.color = 0xffffff00;
    return &image;
}
int main(int argc, char **argv)
{
    short_mask = malloc(9);
    if (!short_mask) return 1;
    memset(short_mask, 0xee, 9);
    short_mask[0] = 255; short_mask[8] = 127;
    int result = file_oracle_main(argc, argv);
    free(short_mask);
    return result;
}
