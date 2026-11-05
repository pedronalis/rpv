// Independent FreeType/HarfBuzz oracle; never linked into the player.
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_MODULE_H
#include FT_MULTIPLE_MASTERS_H
#include <hb-ft.h>
int main(int argc, char **argv) {
    if (argc != 4) return 2;
    FT_Library library; FT_Face face;
    if (FT_Init_FreeType(&library) || FT_New_Face(library, argv[1], 0, &face)) return 3;
    FT_MM_Var *variation = NULL;
    if (!FT_Get_MM_Var(face, &variation)) {
        FT_Fixed *coords = calloc(variation->num_axis, sizeof(FT_Fixed));
        FT_Get_Var_Design_Coordinates(face, variation->num_axis, coords);
        for (unsigned i = 0; i < variation->num_axis; i++) fprintf(stderr, "FreeType face=0 axis=%s default=%.3f current=%.3f\n", variation->axis[i].name, variation->axis[i].def/65536.0, coords[i]/65536.0);
        free(coords); FT_Done_MM_Var(library, variation);
    }
    FT_Bool no_darkening = getenv("RPV_ORACLE_DARKEN") ? 0 : 1;
    FT_Property_Set(library, "cff", "no-stem-darkening", &no_darkening);
    FT_Set_Pixel_Sizes(face, 0, 48);
    hb_font_t *font = hb_ft_font_create_referenced(face);
    hb_ft_font_set_load_flags(font, FT_LOAD_NO_HINTING | FT_LOAD_NO_BITMAP);
    hb_buffer_t *buffer = hb_buffer_create();
    hb_buffer_add_utf8(buffer, argv[2], -1, 0, -1); hb_buffer_guess_segment_properties(buffer);
    hb_shape(font, buffer, NULL, 0);
    unsigned count; hb_glyph_info_t *info = hb_buffer_get_glyph_infos(buffer, &count);
    hb_glyph_position_t *pos = hb_buffer_get_glyph_positions(buffer, &count);
    uint8_t pixels[1200*120] = {0}; int x = 10*64;
    for (unsigned i = 0; i < count; i++) {
        if (FT_Load_Glyph(face, info[i].codepoint, FT_LOAD_NO_HINTING | FT_LOAD_NO_BITMAP) || FT_Render_Glyph(face->glyph, FT_RENDER_MODE_NORMAL)) return 4;
        FT_GlyphSlot g = face->glyph;
        int gx = (x+pos[i].x_offset+32)/64 + g->bitmap_left;
        int gy = 80-(pos[i].y_offset+32)/64-g->bitmap_top;
        for (unsigned y = 0; y < g->bitmap.rows; y++) for (unsigned col = 0; col < g->bitmap.width; col++) {
            int px = gx+col, py = gy+y;
            if (px >= 0 && px < 1200 && py >= 0 && py < 120) {
                uint8_t a = g->bitmap.buffer[y*g->bitmap.pitch+col];
                if (a > pixels[py*1200+px]) pixels[py*1200+px] = a;
            }
        }
        x += pos[i].x_advance;
    }
    FILE *out = fopen(argv[3], "wb"); if (!out) return 5;
    fprintf(out,"P5\n1200 120\n255\n"); fwrite(pixels,1,sizeof(pixels),out); fclose(out);
    hb_buffer_destroy(buffer); hb_font_destroy(font); FT_Done_Face(face); FT_Done_FreeType(library);
    return 0;
}
