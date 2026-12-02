#include "rc_consoles.h"
#include <stdio.h>
int main(){printf("[\n");int first=1;for(unsigned i=1;i<130;i++){const rc_memory_regions_t*r=rc_console_memory_regions(i);const char*n=rc_console_name(i);if(!r||!r->num_regions)continue;printf("%s{\"id\":%u,\"name\":\"%s\",\"regions\":[",first?"":",\n",i,n);first=0;for(unsigned k=0;k<r->num_regions;k++){const rc_memory_region_t*x=&r->region[k];printf("%s{\"ra_start\":%u,\"ra_end\":%u,\"real\":%u,\"type\":%u,\"desc\":\"%s\"}",k?",":"",x->start_address,x->end_address,x->real_address,x->type,x->description);}printf("]}");}printf("\n]\n");}
