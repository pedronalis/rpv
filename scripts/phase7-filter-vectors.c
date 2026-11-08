// Independent CPU oracle. Link to libplacebo7.360.1, never to rpv-image.
// cc scripts/phase7-filter-vectors.c -o /tmp/rpv-filter-oracle -lplacebo -lm
#include <libplacebo/filters.h>
#include <math.h>
#include <stdio.h>

int main(void) {
    const struct pl_filter_config *filters[] = {&pl_filter_bilinear, &pl_filter_catmull_rom, &pl_filter_lanczos};
    const int sizes[][2]={{1,1},{1,7},{7,1},{5,9},{9,5},{17,3},{3,17},{65,33}};
    puts("filter,source,target,offset,row,index,weight");
    for (int f=0;f<3;f++) for (unsigned s=0;s<sizeof sizes/sizeof sizes[0];s++) for (int o=-1;o<=1;o++) {
        int n=sizes[s][0],m=sizes[s][1]; double offset=o*0.25;
        double scale=fmax(1.,(double)n/m),radius=(f+1)*scale;
        for (int row=0;row<m;row++) {
            double sum=0., values[65]={0.};
            double center=(row+0.5)*n/m-0.5+offset;
            for (int k=(int)ceil(center-radius);k<=floor(center+radius);k++) {
                int index=k<0?0:k>=n?n-1:k;
                double w=pl_filter_sample(filters[f],(k-center)/scale);
                values[index]+=w;sum+=w;
            }
            for (int k=0;k<n;k++) if (values[k]!=0.)
                printf("%d,%d,%d,%.17g,%d,%d,%.17g\n",f,n,m,offset,row,k,values[k]/sum);
        }
    }
}
