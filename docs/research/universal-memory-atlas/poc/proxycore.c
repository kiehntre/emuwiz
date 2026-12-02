/* Research only: a transparent libretro proxy core. The frontend loads this file; it loads the real core named in "<own path>.real",
 * forwards all 25 entry points unchanged, and serves memory commands on a private Unix socket (owner-only, peer uid checked).
 * If the real core published no memory map, a map built from "<own path>.map" lines "ID START" (retro memory id, hex start) is published,
 * so the frontend's own READ_CORE_MEMORY works too. No core and no frontend is modified. */
#define _GNU_SOURCE
#include "libretro.h"
#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>
#define X __attribute__((visibility("default")))
static void*h;static char real[4096],self[4096];static pthread_mutex_t mu=PTHREAD_MUTEX_INITIALIZER;static pthread_cond_t cv=PTHREAD_COND_INITIALIZER;
static retro_environment_t fenv;static retro_video_refresh_t fvid;static struct retro_memory_descriptor*D;static unsigned nD;static int coremap,loaded,hold,step;static unsigned long frames;
static struct{char sp[16];size_t off,n;unsigned char v[8];int c;char csp[16];size_t coff;int op;unsigned char cv;}Z[256];static int nZ;
static void*sym(const char*n){if(!h){Dl_info i;dladdr((void*)sym,&i);char p[4200];snprintf(self,sizeof self,"%s",i.dli_fname);snprintf(p,sizeof p,"%s.real",self);FILE*f=fopen(p,"r");if(!f||!fgets(real,sizeof real,f))abort();fclose(f);real[strcspn(real,"\n")]=0;h=dlopen(real,RTLD_NOW|RTLD_LOCAL);if(!h){fprintf(stderr,"proxy: %s\n",dlerror());abort();}}void*s=dlsym(h,n);if(!s)abort();return s;}
#define R(n) ((__typeof__(n)*)({static void*p;if(!p)p=sym(#n);p;}))
static bool env(unsigned c,void*d){
 if(c==RETRO_ENVIRONMENT_SET_MEMORY_MAPS){const struct retro_memory_map*m=d;free(D);D=malloc((m->num_descriptors+1)*sizeof*D);memcpy(D,m->descriptors,m->num_descriptors*sizeof*D);nD=m->num_descriptors;coremap=1;}
 if(c==RETRO_ENVIRONMENT_GET_LIBRETRO_PATH){*(const char**)d=real;return true;}
 return fenv(c,d);}
X void retro_set_environment(retro_environment_t e){fenv=e;R(retro_set_environment)(env);}
X void retro_set_video_refresh(retro_video_refresh_t v){fvid=v;R(retro_set_video_refresh)(v);}
X void retro_set_audio_sample(retro_audio_sample_t a){R(retro_set_audio_sample)(a);}
X void retro_set_audio_sample_batch(retro_audio_sample_batch_t a){R(retro_set_audio_sample_batch)(a);}
X void retro_set_input_poll(retro_input_poll_t a){R(retro_set_input_poll)(a);}
X void retro_set_input_state(retro_input_state_t a){R(retro_set_input_state)(a);}
X void retro_init(void){R(retro_init)();}
X void retro_deinit(void){R(retro_deinit)();}
X unsigned retro_api_version(void){return R(retro_api_version)();}
X void retro_get_system_info(struct retro_system_info*i){R(retro_get_system_info)(i);}
X void retro_get_system_av_info(struct retro_system_av_info*i){R(retro_get_system_av_info)(i);}
X void retro_set_controller_port_device(unsigned p,unsigned d){R(retro_set_controller_port_device)(p,d);}
X void retro_reset(void){pthread_mutex_lock(&mu);R(retro_reset)();pthread_mutex_unlock(&mu);}
X size_t retro_serialize_size(void){return R(retro_serialize_size)();}
X bool retro_serialize(void*d,size_t n){return R(retro_serialize)(d,n);}
X bool retro_unserialize(const void*d,size_t n){pthread_mutex_lock(&mu);bool r=R(retro_unserialize)(d,n);pthread_mutex_unlock(&mu);return r;}
X void retro_cheat_reset(void){R(retro_cheat_reset)();}
X void retro_cheat_set(unsigned i,bool e,const char*c){R(retro_cheat_set)(i,e,c);}
X unsigned retro_get_region(void){return R(retro_get_region)();}
X void*retro_get_memory_data(unsigned i){return R(retro_get_memory_data)(i);}
X size_t retro_get_memory_size(unsigned i){return R(retro_get_memory_size)(i);}
X bool retro_load_game_special(unsigned t,const struct retro_game_info*i,size_t n){return R(retro_load_game_special)(t,i,n);}
static unsigned char*ptr(const char*sp,size_t off,size_t n){unsigned i=atoi(sp+1);size_t z=0;unsigned char*b=0;if(!loaded)return 0;
 if(*sp=='m'){if(!coremap||i>=nD)return 0;b=D[i].ptr;if(b)b+=D[i].offset;z=D[i].len;}else if(*sp=='r'&&i<4){b=R(retro_get_memory_data)(i);z=R(retro_get_memory_size)(i);}
 return b&&off<=z&&n<=z-off?b+off:0;}
X void retro_run(void){pthread_mutex_lock(&mu);if(hold&&!step){if(fvid)fvid(0,0,0,0);pthread_mutex_unlock(&mu);return;}if(step)step--;R(retro_run)();frames++;
 for(int i=0;i<nZ;i++){unsigned char*b=ptr(Z[i].sp,Z[i].off,Z[i].n);if(!b)continue;if(Z[i].c){unsigned char*q=ptr(Z[i].csp,Z[i].coff,1);if(!q||!(Z[i].op=='='?*q==Z[i].cv:Z[i].op=='<'?*q<Z[i].cv:*q>Z[i].cv))continue;}memcpy(b,Z[i].v,Z[i].n);}
 pthread_cond_broadcast(&cv);pthread_mutex_unlock(&mu);}
static size_t unhex(const char*s,unsigned char*o,size_t m){size_t k=0;unsigned x;while(k<m&&sscanf(s+2*k,"%2x",&x)==1)o[k++]=x;return k;}
static void serve(FILE*f){static char L[1<<18];char sp[16],s2[16];unsigned long a,n,a2;unsigned v2;char op,hex[64];
 while(fgets(L,sizeof L,f)){pthread_mutex_lock(&mu);
  if(sscanf(L,"read %15s %lx %lu",sp,&a,&n)==3){unsigned char*b=ptr(sp,a,n),*t=0;if(b){t=malloc(n+1);memcpy(t,b,n);}pthread_mutex_unlock(&mu);if(!t)fprintf(f,"{\"ok\":false,\"error\":\"range\"}\n");else{fprintf(f,"{\"ok\":true,\"hex\":\"");for(size_t i=0;i<n;i++)fprintf(f,"%02x",t[i]);fprintf(f,"\"}\n");free(t);}fflush(f);continue;}
  if(sscanf(L,"write %15s %lx ",sp,&a)==2){unsigned char t[64];size_t k=unhex(strrchr(L,' ')+1,t,64);unsigned char*b=k?ptr(sp,a,k):0;if(b)memcpy(b,t,k);fprintf(f,"{\"ok\":%s}\n",b?"true":"false");}
  else if(!strncmp(L,"freeze ",7)){int k=sscanf(L,"freeze %15s %lx %63s if %15s %lx %c %x",sp,&a,hex,s2,&a2,&op,&v2);if((k==3||k==7)&&nZ<256){strcpy(Z[nZ].sp,sp);Z[nZ].off=a;Z[nZ].n=unhex(hex,Z[nZ].v,8);Z[nZ].c=k==7;if(k==7){strcpy(Z[nZ].csp,s2);Z[nZ].coff=a2;Z[nZ].op=op;Z[nZ].cv=v2;}nZ++;fprintf(f,"{\"ok\":true}\n");}else fprintf(f,"{\"ok\":false}\n");}
  else if(!strncmp(L,"thaw",4)){nZ=0;fprintf(f,"{\"ok\":true}\n");}
  else if(!strncmp(L,"hold",4)){hold=1;fprintf(f,"{\"ok\":true,\"frame\":%lu}\n",frames);}
  else if(!strncmp(L,"resume",6)){hold=0;fprintf(f,"{\"ok\":true}\n");}
  else if(sscanf(L,"frames %lu",&n)==1){unsigned long w=frames+n;if(hold)step=n;while(frames<w&&loaded)pthread_cond_wait(&cv,&mu);fprintf(f,"{\"ok\":true,\"frame\":%lu}\n",frames);}
  else if(!strncmp(L,"regions",7)){fprintf(f,"{\"ok\":true,\"frame\":%lu,\"core_map\":%d,\"ids\":[",frames,coremap);for(int i=0;i<4;i++)fprintf(f,"%s{\"id\":%d,\"size\":%zu,\"data\":%s}",i?",":"",i,loaded?R(retro_get_memory_size)(i):0,loaded&&R(retro_get_memory_data)(i)?"true":"false");fprintf(f,"],\"map\":[");if(coremap)for(unsigned i=0;i<nD;i++)fprintf(f,"%s{\"i\":%u,\"flags\":%lu,\"start\":%zu,\"len\":%zu,\"ptr\":%s}",i?",":"",i,(unsigned long)D[i].flags,D[i].start,D[i].len,D[i].ptr?"true":"false");fprintf(f,"]}\n");}
  else fprintf(f,"{\"ok\":false,\"error\":\"cmd\"}\n");
  pthread_mutex_unlock(&mu);fflush(f);}}
static void*srv(void*u){const char*p=getenv("EX4_SOCK");if(!p)return 0;int s=socket(AF_UNIX,SOCK_STREAM|SOCK_CLOEXEC,0);struct sockaddr_un a={.sun_family=AF_UNIX};if(strlen(p)>=sizeof a.sun_path)return 0;strcpy(a.sun_path,p);unlink(p);mode_t o=umask(0177);if(bind(s,(void*)&a,sizeof a)||listen(s,1))return 0;umask(o);
 for(;;){int c=accept4(s,0,0,SOCK_CLOEXEC);if(c<0)continue;struct ucred k;socklen_t l=sizeof k;if(getsockopt(c,SOL_SOCKET,SO_PEERCRED,&k,&l)||k.uid!=getuid()){close(c);continue;}int c2=dup(c);FILE*i=fdopen(c,"r+");close(c2);setvbuf(i,0,_IOFBF,1<<16);serve(i);fclose(i);}return 0;}
X bool retro_load_game(const struct retro_game_info*g){coremap=0;nD=0;if(!R(retro_load_game)(g))return false;loaded=1;frames=0;
 if(!coremap){char p[4200];snprintf(p,sizeof p,"%s.map",self);FILE*f=fopen(p,"r");unsigned id;unsigned long st;static struct retro_memory_descriptor m[8];unsigned n=0;while(f&&n<8&&fscanf(f,"%u %lx",&id,&st)==2){size_t z=R(retro_get_memory_size)(id);void*d=R(retro_get_memory_data)(id);if(d&&z){memset(&m[n],0,sizeof*m);m[n].ptr=d;m[n].start=st;m[n].len=z;m[n].flags=id==2?RETRO_MEMDESC_SYSTEM_RAM:0;n++;}}if(f)fclose(f);if(n){struct retro_memory_map mm={m,n};fenv(RETRO_ENVIRONMENT_SET_MEMORY_MAPS,&mm);}}
 static int once;if(!once++){pthread_t t;pthread_create(&t,0,srv,0);pthread_detach(t);}return true;}
X void retro_unload_game(void){pthread_mutex_lock(&mu);loaded=0;nZ=0;hold=0;pthread_cond_broadcast(&cv);pthread_mutex_unlock(&mu);R(retro_unload_game)();}
