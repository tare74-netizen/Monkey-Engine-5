/* SPDX-License-Identifier: GPL-3.0-or-later
 * Host fixtures for the RC8-layout read-only inventory. No native services.
 */
#include <assert.h>
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/types.h>
#include <unistd.h>
struct app_info {
    uint32_t app_id; uint64_t opaque; unsigned char title[14]; unsigned char tail[0x3c];
};
extern int monkey_ps5_game_inventory(const int32_t *,unsigned int,int32_t *,unsigned int,unsigned int *);
enum { RECORD=480, CAP=256 };
static unsigned char inventory[4*RECORD];
static size_t used;
static int query_failure, game_kind, system_visible;
static int32_t game_pid, system_pid;
static void record(int32_t pid, const char *name)
{
    assert(used+RECORD<=sizeof(inventory));
    int32_t size=RECORD;
    unsigned char *p=inventory+used;
    memset(p,0,RECORD);
    memcpy(p,&size,4);
    memcpy(p+72,&pid,4);
    memcpy(p+447,name,strlen(name)+1);
    used+=RECORD;
}
static void setup(int game, const char *name)
{
    used=0; query_failure=0; system_visible=1;
    game_pid=(int32_t)getpid()+10;
    system_pid=game_pid+10;
    record((int32_t)getpid(),"Monkey");
    record(system_pid,"Shell");
    if (game) record(game_pid,name);
}
int monkey_mock_sysctl(const int *mib,unsigned int n,void *out,size_t *len,
                       const void *value,size_t value_len)
{
    assert(n==4 && mib[0]==1 && mib[1]==14 && mib[2]==8 && mib[3]==0);
    assert(!value && value_len==0);
    if(query_failure) return -1;
    if(!out){*len=used;return 0;}
    assert(*len>=used); memcpy(out,inventory,used); *len=used;return 0;
}
int sceKernelGetAppInfo(pid_t pid,struct app_info *info)
{
    if(pid==system_pid && system_visible){
        info->app_id=1; memcpy(info->title,"NPXS00001",10);return 0;
    }
    if(pid==game_pid && game_kind==1){
        info->app_id=2; memcpy(info->title,"PPSA12345",10);return 0;
    }
    if(pid==game_pid && game_kind==2){
        info->app_id=3; memcpy(info->title,"CUSA12345",10);return 0;
    }
    if(pid==game_pid && game_kind==3){
        info->app_id=4; memcpy(info->title,"NPXS00002",10);return 0;
    }
    if(pid==game_pid && game_kind==4){info->app_id=5;return 0;}
    return -1;
}
static int scan(const int32_t *prev,unsigned int n,int32_t *games,unsigned int *found)
{
    return monkey_ps5_game_inventory(prev,n,games,CAP,found);
}
int main(void)
{
    int32_t games[CAP]={0}, previous[CAP]={0};
    unsigned int found=0;
    setup(0,""); assert(scan(NULL,0,games,&found)==0 && found==0);
    system_visible=0; assert(scan(NULL,0,games,&found)==2);
    setup(1,"eboot.bin"); game_kind=1;
    assert(scan(NULL,0,games,&found)==1 && found==1 && games[0]==game_pid);
    previous[0]=games[0];
    game_kind=2; assert(scan(previous,1,games,&found)==1 && found==1);
    game_kind=0; assert(scan(previous,1,games,&found)==1 && found==1);
    assert(scan(NULL,0,games,&found)==2 && found==0);
    game_kind=3; assert(scan(previous,1,games,&found)==0 && found==0);
    setup(1,"unknown");game_kind=4;assert(scan(NULL,0,games,&found)==2);
    setup(0,""); assert(scan(previous,1,games,&found)==0 && found==0);
    query_failure=1; assert(scan(previous,1,games,&found)==-1 && found==0);
    setup(0,""); inventory[0]=0;inventory[1]=0;
    assert(scan(NULL,0,games,&found)==-1);
    setup(1,"eboot");game_kind=1; used--;
    assert(scan(NULL,0,games,&found)==-1);
    setup(0,""); memset(inventory+447,'x',RECORD-447);
    assert(scan(NULL,0,games,&found)==-1);
    puts("PASS native activity inventory: idle, games, retained PID, uncertainty and malformed snapshots");
    return 0;
}
