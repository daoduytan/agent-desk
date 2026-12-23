#import <Foundation/Foundation.h>
#import <UserNotifications/UserNotifications.h>
#import <dispatch/dispatch.h>
#include <stdint.h>

typedef void (*ad_notif_callback_t)(
    void *ctx,
    int32_t kind,
    int32_t code,
    const char *text
);

enum {
    AD_NOTIF_PERM_NOT_DETERMINED = 0,
    AD_NOTIF_PERM_AUTHORIZED = 1,
    AD_NOTIF_PERM_DENIED = 2,
    AD_NOTIF_PERM_PROVISIONAL = 3,
    AD_NOTIF_PERM_DEV_FALLBACK = 4,
    AD_NOTIF_PERM_UNAVAILABLE = 5,
};

enum {
    AD_NOTIF_EVENT_PERMISSION = 1,
    AD_NOTIF_EVENT_CLICKED = 2,
    AD_NOTIF_EVENT_ERROR = 3,
};

static char kNotifCallbackQueueKey = 0;

@class ADNotificationState;

@interface ADNotificationDelegate : NSObject <UNUserNotificationCenterDelegate>
@property(nonatomic, weak) ADNotificationState *state;
@end

@interface ADNotificationState : NSObject
@property(nonatomic, assign) void *ctx;
@property(nonatomic, assign) ad_notif_callback_t cb;
@property(nonatomic, strong) dispatch_queue_t queue;
@property(nonatomic, strong) dispatch_queue_t callbackQueue;
@property(nonatomic, assign) BOOL destroyed;
@property(nonatomic, strong) ADNotificationDelegate *delegate;
@property(nonatomic, strong) UNUserNotificationCenter *center;
@end

@implementation ADNotificationState
@end

static int32_t ad_notif_map_auth_status(UNAuthorizationStatus status) {
    switch (status) {
        case UNAuthorizationStatusNotDetermined:
            return AD_NOTIF_PERM_NOT_DETERMINED;
        case UNAuthorizationStatusDenied:
            return AD_NOTIF_PERM_DENIED;
        case UNAuthorizationStatusAuthorized:
            return AD_NOTIF_PERM_AUTHORIZED;
        case UNAuthorizationStatusProvisional:
            return AD_NOTIF_PERM_PROVISIONAL;
        default:
            return AD_NOTIF_PERM_UNAVAILABLE;
    }
}

static void ad_notif_emit_locked(
    ADNotificationState *state,
    int32_t kind,
    int32_t code,
    NSString *text
) {
    if (state.destroyed || state.cb == NULL || state.ctx == NULL || state.callbackQueue == nil) {
        return;
    }
    ADNotificationState *cbState = state;
    ad_notif_callback_t cb = state.cb;
    void *ctx = state.ctx;
    NSString *textCopy = [text copy];
    dispatch_queue_t callbackQueue = state.callbackQueue;
    dispatch_async(callbackQueue, ^{
        @autoreleasepool {
            __block BOOL canEmit = NO;
            dispatch_sync(cbState.queue, ^{
                canEmit = (!cbState.destroyed && cbState.cb != NULL && cbState.ctx != NULL);
            });
            if (!canEmit) {
                return;
            }
            const char *utf8 = (textCopy != nil) ? [textCopy UTF8String] : NULL;
            cb(ctx, kind, code, utf8);
        }
    });
}

static void ad_notif_refresh_permission_with_center(
    ADNotificationState *state,
    UNUserNotificationCenter *center
) {
    if (state == nil || center == nil) {
        return;
    }
    __weak ADNotificationState *weakState = state;
    [center getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
        ADNotificationState *strongState = weakState;
        if (strongState == nil) {
            return;
        }
        int32_t code = ad_notif_map_auth_status(settings.authorizationStatus);
        dispatch_async(strongState.queue, ^{
            if (strongState.destroyed) {
                return;
            }
            ad_notif_emit_locked(strongState, AD_NOTIF_EVENT_PERMISSION, code, nil);
        });
    }];
}

static void ad_notif_submit_request(
    ADNotificationState *state,
    UNUserNotificationCenter *center,
    NSString *identifier,
    NSString *title,
    NSString *subtitle,
    NSString *body,
    BOOL sound,
    NSString *sessionId
) {
    if (state == nil || center == nil) {
        return;
    }
    UNMutableNotificationContent *content = [[UNMutableNotificationContent alloc] init];
    content.title = title;
    if (subtitle != nil && subtitle.length > 0) {
        content.subtitle = subtitle;
    }
    content.body = body;
    if (sound) {
        content.sound = [UNNotificationSound defaultSound];
    }
    if (sessionId != nil && sessionId.length > 0) {
        content.userInfo = @{@"session_id" : sessionId};
    }

    UNNotificationRequest *request =
        [UNNotificationRequest requestWithIdentifier:identifier content:content trigger:nil];
    __weak ADNotificationState *weakState = state;
    [center addNotificationRequest:request
             withCompletionHandler:^(NSError *error) {
                 if (error == nil) {
                     return;
                 }
                 ADNotificationState *strongState = weakState;
                 if (strongState == nil) {
                     return;
                 }
                 NSString *rawMsg = error.localizedDescription;
                 NSString *msg = (rawMsg != nil && rawMsg.length > 0)
                     ? [rawMsg copy]
                     : @"Failed to deliver macOS notification.";
                 dispatch_async(strongState.queue, ^{
                     if (strongState.destroyed) {
                         return;
                     }
                     ad_notif_emit_locked(strongState, AD_NOTIF_EVENT_ERROR, 0, msg);
                 });
             }];
}

@implementation ADNotificationDelegate

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions options))completionHandler {
    (void)center;
    NSString *identifier = notification.request.identifier;
    if (identifier != nil && [identifier hasPrefix:@"test-"]) {
        completionHandler(UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionSound);
        return;
    }
    completionHandler(UNNotificationPresentationOptionNone);
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
didReceiveNotificationResponse:(UNNotificationResponse *)response
         withCompletionHandler:(void (^)(void))completionHandler {
    (void)center;
    ADNotificationState *strongState = self.state;
    id rawSessionId = response.notification.request.content.userInfo[@"session_id"];
    if (strongState != nil && [rawSessionId isKindOfClass:[NSString class]]) {
        NSString *trimmed = [(NSString *)rawSessionId
            stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
        if (trimmed.length > 0) {
            NSString *sessionIdCopy = [trimmed copy];
            dispatch_async(strongState.queue, ^{
                if (strongState.destroyed) {
                    return;
                }
                ad_notif_emit_locked(strongState, AD_NOTIF_EVENT_CLICKED, 0, sessionIdCopy);
            });
        }
    }
    completionHandler();
}

@end

int32_t ad_notif_is_bundled_app(void) {
    @autoreleasepool {
        NSBundle *bundle = [NSBundle mainBundle];
        if (bundle == nil) {
            return 0;
        }
        NSString *ext = bundle.bundleURL.pathExtension;
        NSString *bundleId = bundle.bundleIdentifier;
        if (ext == nil || bundleId == nil || bundleId.length == 0) {
            return 0;
        }
        if ([ext caseInsensitiveCompare:@"app"] != NSOrderedSame) {
            return 0;
        }
        return 1;
    }
}

void *ad_notif_create(void *ctx, ad_notif_callback_t cb) {
    if (!ad_notif_is_bundled_app()) {
        return NULL;
    }
    @autoreleasepool {
        ADNotificationState *state = [[ADNotificationState alloc] init];
        if (state == nil) {
            return NULL;
        }
        dispatch_queue_t queue =
            dispatch_queue_create("com.agentdesk.desktop.notifications", DISPATCH_QUEUE_SERIAL);
        dispatch_queue_t callbackQueue =
            dispatch_queue_create("com.agentdesk.macos-notifications-callbacks", DISPATCH_QUEUE_SERIAL);
        if (queue == nil || callbackQueue == nil) {
            return NULL;
        }
        dispatch_queue_set_specific(
            callbackQueue,
            &kNotifCallbackQueueKey,
            (__bridge void *)callbackQueue,
            NULL
        );

        UNUserNotificationCenter *center = [UNUserNotificationCenter currentNotificationCenter];
        if (center == nil) {
            return NULL;
        }

        ADNotificationDelegate *delegate = [[ADNotificationDelegate alloc] init];
        if (delegate == nil) {
            return NULL;
        }
        delegate.state = state;

        state.ctx = ctx;
        state.cb = cb;
        state.queue = queue;
        state.callbackQueue = callbackQueue;
        state.destroyed = NO;
        state.delegate = delegate;
        state.center = center;

        center.delegate = delegate;
        ad_notif_refresh_permission_with_center(state, center);
        return (void *)CFBridgingRetain(state);
    }
}

void ad_notif_destroy(void *handle) {
    if (handle == NULL) {
        return;
    }
    @autoreleasepool {
        ADNotificationState *state = (__bridge ADNotificationState *)handle;
        dispatch_queue_t queue = state.queue;
        dispatch_queue_t callbackQueue = state.callbackQueue;
        dispatch_sync(queue, ^{
            state.destroyed = YES;
            state.cb = NULL;
            state.ctx = NULL;
            UNUserNotificationCenter *center = state.center;
            ADNotificationDelegate *delegate = state.delegate;
            state.delegate = nil;
            state.center = nil;
            if (center != nil && delegate != nil && center.delegate == delegate) {
                center.delegate = nil;
            }
        });
        if (callbackQueue != nil &&
            dispatch_get_specific(&kNotifCallbackQueueKey) != (__bridge void *)callbackQueue) {
            dispatch_sync(callbackQueue, ^{});
        }
        (void)CFBridgingRelease(handle);
    }
}

void ad_notif_refresh_permission(void *handle) {
    if (handle == NULL) {
        return;
    }
    @autoreleasepool {
        ADNotificationState *state = (__bridge ADNotificationState *)handle;
        dispatch_async(state.queue, ^{
            if (state.destroyed || state.center == nil) {
                return;
            }
            ad_notif_refresh_permission_with_center(state, state.center);
        });
    }
}

void ad_notif_request_permission(void *handle) {
    if (handle == NULL) {
        return;
    }
    @autoreleasepool {
        ADNotificationState *state = (__bridge ADNotificationState *)handle;
        __weak ADNotificationState *weakState = state;
        dispatch_async(state.queue, ^{
            if (state.destroyed || state.center == nil) {
                return;
            }
            UNUserNotificationCenter *center = state.center;
            UNAuthorizationOptions options =
                UNAuthorizationOptionAlert | UNAuthorizationOptionSound | UNAuthorizationOptionBadge;
            [center requestAuthorizationWithOptions:options
                                  completionHandler:^(BOOL granted, NSError *error) {
                                      (void)granted;
                                      (void)error;
                                      ADNotificationState *strongState = weakState;
                                      if (strongState == nil) {
                                          return;
                                      }
                                      dispatch_async(strongState.queue, ^{
                                          if (strongState.destroyed) {
                                              return;
                                          }
                                          ad_notif_refresh_permission_with_center(strongState, center);
                                      });
                                  }];
        });
    }
}

void ad_notif_deliver(
    void *handle,
    const char *id_utf8,
    const char *title_utf8,
    const char *subtitle_utf8,
    const char *body_utf8,
    int32_t sound,
    const char *session_id_utf8
) {
    if (handle == NULL || id_utf8 == NULL || title_utf8 == NULL || body_utf8 == NULL) {
        return;
    }
    @autoreleasepool {
        NSString *identifier = [NSString stringWithUTF8String:id_utf8];
        NSString *title = [NSString stringWithUTF8String:title_utf8];
        NSString *body = [NSString stringWithUTF8String:body_utf8];
        if (identifier == nil || identifier.length == 0 || title == nil || body == nil) {
            return;
        }
        NSString *subtitle = (subtitle_utf8 != NULL) ? [NSString stringWithUTF8String:subtitle_utf8] : nil;
        NSString *sessionId = (session_id_utf8 != NULL) ? [NSString stringWithUTF8String:session_id_utf8] : nil;
        BOOL playSound = (sound != 0);
        BOOL isTest = [identifier hasPrefix:@"test-"];

        ADNotificationState *state = (__bridge ADNotificationState *)handle;
        __weak ADNotificationState *weakState = state;
        dispatch_async(state.queue, ^{
            if (state.destroyed || state.center == nil) {
                return;
            }
            UNUserNotificationCenter *center = state.center;
            [center getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
                ADNotificationState *strongState = weakState;
                if (strongState == nil) {
                    return;
                }
                int32_t status = ad_notif_map_auth_status(settings.authorizationStatus);
                if (status == AD_NOTIF_PERM_NOT_DETERMINED) {
                    dispatch_async(strongState.queue, ^{
                        if (strongState.destroyed) {
                            return;
                        }
                        UNAuthorizationOptions options =
                            UNAuthorizationOptionAlert | UNAuthorizationOptionSound | UNAuthorizationOptionBadge;
                        [center requestAuthorizationWithOptions:options
                                              completionHandler:^(BOOL granted, NSError *authError) {
                                                  ADNotificationState *afterState = weakState;
                                                  if (afterState == nil) {
                                                      return;
                                                  }
                                                  NSString *errMsg = nil;
                                                  if (!granted && isTest) {
                                                      NSString *rawErr = authError.localizedDescription;
                                                      errMsg = (rawErr != nil && rawErr.length > 0)
                                                          ? [rawErr copy]
                                                          : @"Notifications are blocked in macOS System Settings. Enable Agent Desk in System Settings → Notifications.";
                                                  }
                                                  dispatch_async(afterState.queue, ^{
                                                      if (afterState.destroyed) {
                                                          return;
                                                      }
                                                      ad_notif_refresh_permission_with_center(afterState, center);
                                                      if (granted) {
                                                          ad_notif_submit_request(
                                                              afterState,
                                                              center,
                                                              identifier,
                                                              title,
                                                              subtitle,
                                                              body,
                                                              playSound,
                                                              sessionId
                                                          );
                                                      } else if (isTest && errMsg != nil) {
                                                          ad_notif_emit_locked(
                                                              afterState,
                                                              AD_NOTIF_EVENT_ERROR,
                                                              0,
                                                              errMsg
                                                          );
                                                      }
                                                  });
                                              }];
                    });
                    return;
                }
                if (status == AD_NOTIF_PERM_AUTHORIZED || status == AD_NOTIF_PERM_PROVISIONAL) {
                    dispatch_async(strongState.queue, ^{
                        if (strongState.destroyed) {
                            return;
                        }
                        ad_notif_emit_locked(strongState, AD_NOTIF_EVENT_PERMISSION, status, nil);
                        ad_notif_submit_request(
                            strongState,
                            center,
                            identifier,
                            title,
                            subtitle,
                            body,
                            playSound,
                            sessionId
                        );
                    });
                    return;
                }
                if (status == AD_NOTIF_PERM_DENIED) {
                    dispatch_async(strongState.queue, ^{
                        if (strongState.destroyed) {
                            return;
                        }
                        ad_notif_emit_locked(strongState, AD_NOTIF_EVENT_PERMISSION, AD_NOTIF_PERM_DENIED, nil);
                        if (isTest) {
                            ad_notif_emit_locked(
                                strongState,
                                AD_NOTIF_EVENT_ERROR,
                                0,
                                @"Notifications are blocked in macOS System Settings. Enable Agent Desk in System Settings → Notifications."
                            );
                        }
                    });
                    return;
                }
                if (isTest) {
                    dispatch_async(strongState.queue, ^{
                        if (strongState.destroyed) {
                            return;
                        }
                        ad_notif_emit_locked(
                            strongState,
                            AD_NOTIF_EVENT_ERROR,
                            0,
                            @"Desktop notifications are unavailable on this Mac."
                        );
                    });
                }
            }];
        });
    }
}
