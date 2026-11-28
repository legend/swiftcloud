// Which app gets the media keys, and send it one: `scripts/tools/nowplaying.sh [command]`.
// MediaRemote only answers Apple-signed processes, so this is loaded into /usr/bin/perl.
// Commands: 0 play, 1 pause, 2 play/pause, 4 next, 5 previous.
#import <Foundation/Foundation.h>
#include <dlfcn.h>
#include <libproc.h>
typedef void (*PIDFn)(dispatch_queue_t, void (^)(int));
typedef Boolean (*SendFn)(int, NSDictionary *);
typedef void (*InfoFn)(dispatch_queue_t, void (^)(NSDictionary *));
__attribute__((constructor)) static void probe(void) {
    void *h = dlopen("/System/Library/PrivateFrameworks/MediaRemote.framework/MediaRemote", RTLD_NOW);
    PIDFn pidFn = (PIDFn)dlsym(h, "MRMediaRemoteGetNowPlayingApplicationPID");
    InfoFn infoFn = (InfoFn)dlsym(h, "MRMediaRemoteGetNowPlayingInfo");
    dispatch_semaphore_t s = dispatch_semaphore_create(0);
    dispatch_queue_t q = dispatch_queue_create("p", 0);
    pidFn(q, ^(int pid) { char buf[4096] = "?"; proc_pidpath(pid, buf, sizeof buf); printf("now playing pid %d %s\n", pid, buf); dispatch_semaphore_signal(s); });
    dispatch_semaphore_wait(s, dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC));
    infoFn(q, ^(NSDictionary *d) { printf("title=%s rate=%s\n", [[d[@"kMRMediaRemoteNowPlayingInfoTitle"] description] UTF8String], [[d[@"kMRMediaRemoteNowPlayingInfoPlaybackRate"] description] UTF8String]); dispatch_semaphore_signal(s); });
    dispatch_semaphore_wait(s, dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC));
    const char *c = getenv("PROBE_CMD");
    if (c && *c) { SendFn send = (SendFn)dlsym(h, "MRMediaRemoteSendCommand"); printf("sent %s: %d\n", c, send(atoi(c), nil)); }
    fflush(stdout);
}
