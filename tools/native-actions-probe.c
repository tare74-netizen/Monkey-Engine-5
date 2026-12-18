/* SPDX-License-Identifier: GPL-3.0-or-later
 * Host-only mock service test; never contacts or mutates a console.
 */
#include <assert.h>
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern int monkey_ps5_request_standard_install(const char *, const unsigned char *, unsigned int, int *);
extern int monkey_ps5_request_standard_launch(const unsigned char *, unsigned int, int *);
extern int monkey_ps5_request_standard_eject(unsigned int,const unsigned char *,const unsigned char *,unsigned int);

extern int monkey_ps5_title_dir_available(void);
extern int monkey_ps5_register_title_dir(const char *,const unsigned char *,unsigned int,int *);
static int directory_calls, directory_result, publish_title;
static int init_status, end_status, exists_status, active_status, install_status, launch_status;
static unsigned char exists_value;
static int opened, closed, installs, launches;
static const unsigned char title[] = "PPSA12345";

int sceAppInstUtilInitialize(void) { ++opened; return init_status; }
int sceAppInstUtilTerminate(void) { ++closed; return end_status; }
int sceAppInstUtilAppExists(const unsigned char *id, unsigned char *exists)
{
    assert(strcmp((const char *)id, (const char *)title) == 0);
    if (!exists_status) *exists = exists_value;
    return exists_status;
}
int sceAppInstUtilAppIsInInstalling(const unsigned char *id)
{
    assert(strcmp((const char *)id, (const char *)title) == 0);
    return active_status;
}
int sceAppInstUtilAppInstallPkg(const char *path, uint64_t option)
{
    assert(strcmp(path, "/data/sample.pkg") == 0);
    assert(option == 0);
    ++installs;
    return install_status;
}
int sceAppInstUtilAppInstallTitleDir(const unsigned char *id,const char *parent,void *options)
{
    assert(strcmp((const char *)id,(const char *)title)==0);
    assert(strcmp(parent,"/data/sample/")==0 && options==NULL);
    ++directory_calls;
    if (publish_title) exists_value=1;
    return directory_result;
}
int sceSystemServiceLaunchApp(const unsigned char *id, const char *const *argv, const void *param)
{
    assert(strcmp((const char *)id, (const char *)title) == 0);
    assert(!argv && !param);
    ++launches;
    return launch_status;
}

static int mount_status=1, eject_status, ejects;
static unsigned char mount_id[8]={1,2,3,4,5,6,7,8};
static const unsigned char mount_source[]="device-a";
int monkey_ps5_usb_mount_identity(unsigned int slot,unsigned char *id,unsigned int size,
                                unsigned char *source,unsigned int capacity)
{
    assert(slot==0 && size==8 && capacity==1024);
    if(mount_status!=1)return mount_status;
    memcpy(id,mount_id,8);
    memset(source,0,capacity);
    memcpy(source,mount_source,sizeof(mount_source));
    return 1;
}
int sceShellCoreUtilRequestEjectDevice(const char *path)
{
    assert(strcmp(path,"/mnt/usb0")==0);
    ++ejects;
    return eject_status;
}
static void test_eject(void)
{
    unsigned char expected[8];
    memcpy(expected,mount_id,8);
    assert(monkey_ps5_request_standard_eject(8,expected,mount_source,8)==-EINVAL);
    assert(monkey_ps5_request_standard_eject(0,expected,mount_source,9)==-EINVAL);
    mount_status=0;
    assert(monkey_ps5_request_standard_eject(0,expected,mount_source,8)==-ESTALE);
    mount_status=-1;
    assert(monkey_ps5_request_standard_eject(0,expected,mount_source,8)==-ESTALE);
    mount_status=1;
    mount_id[0]=9;
    assert(monkey_ps5_request_standard_eject(0,expected,mount_source,8)==-ESTALE);
    mount_id[0]=1;
    assert(monkey_ps5_request_standard_eject(0,expected,(const unsigned char *)"device-b",8)==-ESTALE);
    assert(monkey_ps5_request_standard_eject(0,expected,mount_source,7)==-ESTALE);
    assert(ejects==0);
    eject_status=-EBUSY;
    assert(monkey_ps5_request_standard_eject(0,expected,mount_source,8)==-EBUSY);
    eject_status=0;
    assert(monkey_ps5_request_standard_eject(0,expected,mount_source,8)==0);
    assert(ejects==2);
    puts("Native USB eject request mock gate: PASS (no device operations)");
}
int main(void)
{
    test_eject();
    int attempted = -1;
    assert(monkey_ps5_request_standard_install("relative.pkg", title, 10, &attempted) == -EINVAL);
    assert(attempted == 0);
    assert(monkey_ps5_request_standard_launch(title, 9, &attempted) == -EINVAL);
    assert(attempted == 0 && opened == 0);
    exists_value = 1;
    assert(monkey_ps5_request_standard_install("/data/sample.pkg", title, 10, &attempted) == -EEXIST);
    assert(attempted == 0 && installs == 0 && opened == closed);
    exists_value = 0;
    active_status = 1;
    assert(monkey_ps5_request_standard_install("/data/sample.pkg", title, 10, &attempted) == -EBUSY);
    assert(attempted == 0 && installs == 0 && opened == closed);
    active_status = 0;
    exists_status = -EIO;
    assert(monkey_ps5_request_standard_install("/data/sample.pkg", title, 10, &attempted) == -EIO);
    assert(attempted == 0 && installs == 0 && opened == closed);
    exists_status = 0;
    assert(monkey_ps5_request_standard_install("/data/sample.pkg", title, 10, &attempted) == 0);
    assert(attempted == 1 && installs == 1 && opened == closed);
    install_status = -EPERM;
    assert(monkey_ps5_request_standard_install("/data/sample.pkg", title, 10, &attempted) == -EPERM);
    assert(attempted == 1 && installs == 2 && opened == closed);
    assert(monkey_ps5_request_standard_launch(title, 10, &attempted) == -ENOENT);
    assert(attempted == 0 && launches == 0 && opened == closed);
    exists_value = 1;
    active_status = 1;
    assert(monkey_ps5_request_standard_launch(title, 10, &attempted) == -EBUSY);
    assert(attempted == 0 && launches == 0 && opened == closed);
    active_status = 0;
    end_status = -EIO;
    assert(monkey_ps5_request_standard_launch(title, 10, &attempted) == -EIO);
    assert(attempted == 0 && launches == 0 && opened == closed);
    end_status = 0;
    launch_status = -EPERM;
    assert(monkey_ps5_request_standard_launch(title, 10, &attempted) == -EPERM);
    assert(attempted == 1 && launches == 1 && opened == closed);
    launch_status = 0;
    assert(monkey_ps5_request_standard_launch(title, 10, &attempted) == 0);
    assert(attempted == 1 && launches == 2 && opened == closed);
    init_status = -EPERM;
    assert(monkey_ps5_request_standard_launch(title, 10, &attempted) == -EPERM);
    assert(attempted == 0 && launches == 2 && opened == closed + 1);
    init_status=0;
    assert(monkey_ps5_title_dir_available()==1);
    assert(monkey_ps5_register_title_dir("/data/sample/",title,10,&attempted)==-EEXIST && !attempted);
    exists_value=0;
    assert(monkey_ps5_register_title_dir("/data/../sample/",title,10,&attempted)==-EINVAL && !attempted);
    active_status=1;
    assert(monkey_ps5_register_title_dir("/data/sample/",title,10,&attempted)==-EBUSY && !attempted);
    active_status=0;
    assert(directory_calls==0);
    directory_result=-EPERM;
    assert(monkey_ps5_register_title_dir("/data/sample/",title,10,&attempted)==-EPERM && attempted);
    directory_result=0;
    assert(monkey_ps5_register_title_dir("/data/sample/",title,10,&attempted)==1 && attempted);
    publish_title=1;
    assert(monkey_ps5_register_title_dir("/data/sample/",title,10,&attempted)==0 && attempted);
    assert(directory_calls==3 && opened==closed+1);
    puts("Native standard service mock gate: PASS (no console calls)");
    return 0;
}
