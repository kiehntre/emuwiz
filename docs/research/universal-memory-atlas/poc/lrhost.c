/* Headless libretro probe host (research only). One core, one content, text commands on stdin, one reply line each.
 * The core's own stdout goes to stderr, so replies can never be confused with core output. */
#define _GNU_SOURCE
#include "libretro.h"
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#include <unistd.h>
#include <ctype.h>
static FILE *O; static const char *SDIR; static struct retro_memory_map M; static struct retro_memory_descriptor *MD; static char **MA;
static int nmaps,hw=-1,fmt,achv=-1,nvars; static unsigned pad; static struct{char*k,*v;int o;}V[4096];
static void logcb(enum retro_log_level l,const char*f,...){va_list a;va_start(a,f);vfprintf(stderr,f,a);va_end(a);}
/* o=1: a command-line override; it wins over any default the core registers, before or after. */
static void addo(const char*k,const char*v,int o){if(k&&v&&nvars<4096){V[nvars].k=strdup(k);V[nvars].v=strdup(v);V[nvars++].o=o;}}
static void addv(const char*k,const char*v){addo(k,v,0);}
static void legacy(const struct retro_variable*v){for(;v&&v->key;v++){const char*s=v->value?strchr(v->value,';'):0;if(!s)continue;s++;while(*s==' ')s++;char*d=strdup(s);char*b=strchr(d,'|');if(b)*b=0;addv(v->key,d);}}
static void v1(const struct retro_core_option_definition*d){for(;d&&d->key;d++)addv(d->key,d->default_value?d->default_value:d->values[0].value);}
static void v2(const struct retro_core_options_v2*o){if(o)for(const struct retro_core_option_v2_definition*d=o->definitions;d&&d->key;d++)addv(d->key,d->default_value?d->default_value:d->values[0].value);}
static bool env(unsigned c,void*d){switch(c){
 case RETRO_ENVIRONMENT_GET_LOG_INTERFACE:((struct retro_log_callback*)d)->log=logcb;return true;
 case RETRO_ENVIRONMENT_GET_CAN_DUPE:*(bool*)d=true;return true;
 case RETRO_ENVIRONMENT_SET_PIXEL_FORMAT:fmt=*(int*)d;return true;
 case RETRO_ENVIRONMENT_GET_SYSTEM_DIRECTORY:case RETRO_ENVIRONMENT_GET_SAVE_DIRECTORY:case RETRO_ENVIRONMENT_GET_CORE_ASSETS_DIRECTORY:*(const char**)d=SDIR;return true;
 case RETRO_ENVIRONMENT_GET_CORE_OPTIONS_VERSION:*(unsigned*)d=2;return true;
 case RETRO_ENVIRONMENT_SET_VARIABLES:legacy(d);return true;
 case RETRO_ENVIRONMENT_SET_CORE_OPTIONS:v1(d);return true;
 case RETRO_ENVIRONMENT_SET_CORE_OPTIONS_INTL:v1(((struct retro_core_options_intl*)d)->us);return true;
 case RETRO_ENVIRONMENT_SET_CORE_OPTIONS_V2:v2(d);return true;
 case RETRO_ENVIRONMENT_SET_CORE_OPTIONS_V2_INTL:v2(((struct retro_core_options_v2_intl*)d)->us);return true;
 case RETRO_ENVIRONMENT_GET_VARIABLE:{struct retro_variable*v=d;v->value=0;for(int o=1;o>=0;o--)for(int i=0;i<nvars;i++)if(V[i].o==o&&v->key&&!strcmp(V[i].k,v->key)){v->value=V[i].v;return true;}return false;}
 case RETRO_ENVIRONMENT_GET_VARIABLE_UPDATE:*(bool*)d=false;return true;
 case RETRO_ENVIRONMENT_SET_MEMORY_MAPS:{const struct retro_memory_map*m=d;nmaps++;free(MD);free(MA);MD=calloc(m->num_descriptors+1,sizeof*MD);MA=calloc(m->num_descriptors+1,sizeof*MA);
   for(unsigned i=0;i<m->num_descriptors;i++){MD[i]=m->descriptors[i];MA[i]=MD[i].addrspace?strdup(MD[i].addrspace):0;}M.num_descriptors=m->num_descriptors;return true;}
 case RETRO_ENVIRONMENT_SET_SUPPORT_ACHIEVEMENTS:achv=*(bool*)d;return true;
 case RETRO_ENVIRONMENT_SET_HW_RENDER:hw=((struct retro_hw_render_callback*)d)->context_type;return false;
 case RETRO_ENVIRONMENT_GET_INPUT_BITMASKS:return true;
 case RETRO_ENVIRONMENT_GET_LANGUAGE:*(unsigned*)d=0;return true;
 case RETRO_ENVIRONMENT_SET_SUPPORT_NO_GAME:if(c==RETRO_ENVIRONMENT_SET_SUPPORT_NO_GAME)return true;case RETRO_ENVIRONMENT_SET_INPUT_DESCRIPTORS:case RETRO_ENVIRONMENT_SET_CONTROLLER_INFO:case RETRO_ENVIRONMENT_SET_GEOMETRY:case RETRO_ENVIRONMENT_SET_PERFORMANCE_LEVEL:case RETRO_ENVIRONMENT_SET_CORE_OPTIONS_DISPLAY:return true;
 default:return false;}}
static void vid(const void*a,unsigned b,unsigned c,size_t d){} static void as(int16_t l,int16_t r){} static size_t ab(const int16_t*d,size_t n){return n;} static void ip(void){}
static int16_t is(unsigned p,unsigned d,unsigned i,unsigned id){if(p||(d&0xff)!=RETRO_DEVICE_JOYPAD)return 0;return id==RETRO_DEVICE_ID_JOYPAD_MASK?(int16_t)pad:(pad>>id)&1;}
#define F(n) static __typeof__(n)*p_##n;
F(retro_set_environment)F(retro_set_video_refresh)F(retro_set_audio_sample)F(retro_set_audio_sample_batch)F(retro_set_input_poll)F(retro_set_input_state)F(retro_init)F(retro_get_system_info)F(retro_get_system_av_info)F(retro_load_game)F(retro_run)F(retro_get_memory_data)F(retro_get_memory_size)F(retro_cheat_set)F(retro_cheat_reset)F(retro_serialize)F(retro_serialize_size)F(retro_unserialize)F(retro_get_region)F(retro_set_controller_port_device)
static void js(const char*s){fputc('"',O);for(;s&&*s;s++){if(*s=='"'||*s=='\\')fprintf(O,"\\%c",*s);else if((unsigned char)*s<32||(unsigned char)*s>126)fputc('?',O);else fputc(*s,O);}fputc('"',O);}
static unsigned char*ptr(const char*sp,size_t off,size_t n){size_t z=0;unsigned char*b=0;
 if(sp[0]=='m'){unsigned i=atoi(sp+1);if(i>=M.num_descriptors)return 0;b=MD[i].ptr;if(b)b+=MD[i].offset;z=MD[i].len;}
 else{unsigned i=atoi(sp+1);b=p_retro_get_memory_data(i);z=p_retro_get_memory_size(i);}
 return b&&off<=z&&n<=z-off?b+off:0;}
int main(int c,char**v){if(c<3)return 2;O=fdopen(dup(1),"w");dup2(2,1);setvbuf(O,0,_IOLBF,0);
 SDIR=v[2];void*h=dlopen(v[1],RTLD_NOW|RTLD_LOCAL);if(!h){fprintf(O,"{\"ok\":false,\"stage\":\"dlopen\",\"error\":");js(dlerror());fprintf(O,"}\n");return 3;}
#undef F
#define F(n) *(void**)&p_##n=dlsym(h,#n);
F(retro_set_environment)F(retro_set_video_refresh)F(retro_set_audio_sample)F(retro_set_audio_sample_batch)F(retro_set_input_poll)F(retro_set_input_state)F(retro_init)F(retro_get_system_info)F(retro_get_system_av_info)F(retro_load_game)F(retro_run)F(retro_get_memory_data)F(retro_get_memory_size)F(retro_cheat_set)F(retro_cheat_reset)F(retro_serialize)F(retro_serialize_size)F(retro_unserialize)F(retro_get_region)F(retro_set_controller_port_device)
 struct retro_system_info si={0};p_retro_get_system_info(&si);
 fprintf(O,"{\"ok\":true,\"stage\":\"info\",\"name\":");js(si.library_name);fprintf(O,",\"version\":");js(si.library_version);fprintf(O,",\"ext\":");js(si.valid_extensions);fprintf(O,",\"fullpath\":%d}\n",si.need_fullpath);
 p_retro_set_environment(env);
 for(int i=4;i<c;i++){char*e=strchr(v[i],'=');if(e){*e=0;addo(v[i],e+1,1);}}
 p_retro_init();p_retro_set_video_refresh(vid);p_retro_set_audio_sample(as);p_retro_set_audio_sample_batch(ab);p_retro_set_input_poll(ip);p_retro_set_input_state(is);fprintf(O,"{\"ok\":true,\"stage\":\"init\"}\n");
 bool ok;if(c>3&&strcmp(v[3],"-")){FILE*f=fopen(v[3],"rb");if(!f){fprintf(O,"{\"ok\":false,\"stage\":\"open\"}\n");return 4;}fseek(f,0,2);long z=ftell(f);rewind(f);void*b=malloc(z?z:1);if(fread(b,1,z,f)!=(size_t)z)return 4;fclose(f);
  struct retro_game_info g={v[3],si.need_fullpath?0:b,si.need_fullpath?0:(size_t)z,0};ok=p_retro_load_game(&g);}else ok=p_retro_load_game(0);
 fprintf(O,"{\"ok\":%s,\"stage\":\"load\",\"hw\":%d}\n",ok?"true":"false",hw);if(!ok)_exit(5);
 struct retro_system_av_info av;memset(&av,0,sizeof av);p_retro_get_system_av_info(&av);
 static char L[1<<20];char sp[16];unsigned long a,n;
 while(fgets(L,sizeof L,stdin)){
  if(sscanf(L,"frames %lu",&n)==1){while(n--)p_retro_run();fprintf(O,"{\"ok\":true}\n");}
  else if(sscanf(L,"pad %lx",&n)==1){pad=n;fprintf(O,"{\"ok\":true}\n");}
  else if(!strncmp(L,"regions",7)){fprintf(O,"{\"ok\":true,\"fps\":%.4f,\"map_calls\":%d,\"achievements\":%d,\"ids\":[",av.timing.fps,nmaps,achv);
   for(int i=0;i<4;i++)fprintf(O,"%s{\"id\":%d,\"size\":%zu,\"data\":%s}",i?",":"",i,p_retro_get_memory_size(i),p_retro_get_memory_data(i)?"true":"false");
   fprintf(O,"],\"map\":[");for(unsigned i=0;i<M.num_descriptors;i++){fprintf(O,"%s{\"i\":%u,\"flags\":%lu,\"start\":%zu,\"select\":%zu,\"disconnect\":%zu,\"len\":%zu,\"offset\":%zu,\"ptr\":%s,\"alias\":%d,\"space\":",i?",":"",i,(unsigned long)MD[i].flags,MD[i].start,MD[i].select,MD[i].disconnect,MD[i].len,MD[i].offset,MD[i].ptr?"true":"false",MD[i].ptr&&MD[i].ptr==p_retro_get_memory_data(2)?2:MD[i].ptr&&MD[i].ptr==p_retro_get_memory_data(0)?0:-1);js(MA[i]);fputc('}',O);}fprintf(O,"]}\n");}
  else if(sscanf(L,"read %15s %lx %lu",sp,&a,&n)==3){unsigned char*b=ptr(sp,a,n);if(!b){fprintf(O,"{\"ok\":false,\"error\":\"range\"}\n");continue;}fprintf(O,"{\"ok\":true,\"hex\":\"");for(unsigned long i=0;i<n;i++)fprintf(O,"%02x",b[i]);fprintf(O,"\"}\n");}
  else if(sscanf(L,"write %15s %lx ",sp,&a)==2){char*q=strrchr(L,' ')+1;size_t k=strcspn(q,"\r\n")/2;unsigned char*b=ptr(sp,a,k);if(!b){fprintf(O,"{\"ok\":false,\"error\":\"range\"}\n");continue;}for(size_t i=0;i<k;i++){unsigned x;sscanf(q+2*i,"%2x",&x);b[i]=x;}fprintf(O,"{\"ok\":true}\n");}
  else if(sscanf(L,"cheat %lu ",&n)==1){char*q=strrchr(L,' ')+1;q[strcspn(q,"\r\n")]=0;p_retro_cheat_set(n,true,q);fprintf(O,"{\"ok\":true}\n");}
  else if(!strncmp(L,"cheatreset",10)){p_retro_cheat_reset();fprintf(O,"{\"ok\":true}\n");}
  else if(!strncmp(L,"state",5)){size_t z=p_retro_serialize_size();void*b=malloc(z+1);bool k=z&&p_retro_serialize(b,z);fprintf(O,"{\"ok\":%s,\"size\":%zu}\n",k?"true":"false",z);free(b);}
  else if(!strncmp(L,"quit",4))break; else fprintf(O,"{\"ok\":false,\"error\":\"cmd\"}\n");}
 fflush(O);_exit(0);}
