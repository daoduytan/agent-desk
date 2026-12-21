#import <AVFoundation/AVFoundation.h>
#import <Foundation/Foundation.h>
#import <Speech/Speech.h>
#import <dispatch/dispatch.h>
#include <stdint.h>

typedef void (*ad_stt_callback_t)(
    void *ctx,
    uint64_t generation,
    int32_t kind,
    int32_t code,
    const char *text
);

enum {
    AD_STT_PERM_NOT_DETERMINED = 0,
    AD_STT_PERM_AUTHORIZED = 1,
    AD_STT_PERM_MIC_DENIED = 2,
    AD_STT_PERM_SPEECH_DENIED = 3,
    AD_STT_PERM_RESTRICTED = 4,
    AD_STT_PERM_UNAVAILABLE = 5,
};

enum {
    AD_STT_EVENT_INTERIM = 1,
    AD_STT_EVENT_FINAL = 2,
    AD_STT_EVENT_ERROR = 3,
    AD_STT_EVENT_STOPPED = 4,
    AD_STT_EVENT_PERMISSION = 5,
};

static char kCallbackQueueKey = 0;

@interface ADSttState : NSObject
@property(nonatomic, assign) void *ctx;
@property(nonatomic, assign) ad_stt_callback_t cb;
@property(nonatomic, strong) dispatch_queue_t queue;
@property(nonatomic, strong) dispatch_queue_t callbackQueue;
@property(nonatomic, assign) BOOL destroyed;
@property(nonatomic, assign) uint64_t activeGeneration;
@property(nonatomic, assign) BOOL isListening;
@property(nonatomic, assign) BOOL finalDelivered;
@property(nonatomic, copy) NSString *lastTranscript;
@property(nonatomic, strong) AVAudioEngine *audioEngine;
@property(nonatomic, strong) SFSpeechRecognizer *speechRecognizer;
@property(nonatomic, strong) SFSpeechAudioBufferRecognitionRequest *recognitionRequest;
@property(nonatomic, strong) SFSpeechRecognitionTask *recognitionTask;
@property(nonatomic, assign) BOOL tapInstalled;
@end

@implementation ADSttState
@end

static void ad_stt_emit_locked(
    ADSttState *state,
    uint64_t generation,
    int32_t kind,
    int32_t code,
    NSString *text
) {
    if (state.destroyed || state.cb == NULL || state.callbackQueue == nil) {
        return;
    }
    ADSttState *cbState = state;
    ad_stt_callback_t cb = state.cb;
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
            cb(ctx, generation, kind, code, utf8);
        }
    });
}

static void ad_stt_cleanup_locked(ADSttState *state) {
    AVAudioEngine *engine = state.audioEngine;
    SFSpeechAudioBufferRecognitionRequest *request = state.recognitionRequest;
    SFSpeechRecognitionTask *task = state.recognitionTask;
    BOOL tapInstalled = state.tapInstalled;

    state.audioEngine = nil;
    state.recognitionRequest = nil;
    state.recognitionTask = nil;
    state.speechRecognizer = nil;
    state.tapInstalled = NO;
    state.isListening = NO;
    state.lastTranscript = nil;

    if (engine != nil) {
        @try {
            if (engine.isRunning) {
                [engine stop];
            }
        } @catch (NSException *ex) {
            (void)ex;
        }
        if (tapInstalled) {
            @try {
                [engine.inputNode removeTapOnBus:0];
            } @catch (NSException *ex) {
                (void)ex;
            }
        }
    }

    if (request != nil) {
        @try {
            [request endAudio];
        } @catch (NSException *ex) {
            (void)ex;
        }
    }

    if (task != nil) {
        @try {
            [task cancel];
        } @catch (NSException *ex) {
            (void)ex;
        }
    }
}

void *ad_stt_create(void *ctx, ad_stt_callback_t cb) {
    @autoreleasepool {
        ADSttState *state = [[ADSttState alloc] init];
        if (state == nil) {
            return NULL;
        }
        dispatch_queue_t queue = dispatch_queue_create("com.agentdesk.desktop.stt", DISPATCH_QUEUE_SERIAL);
        dispatch_queue_t callbackQueue =
            dispatch_queue_create("com.agentdesk.macos-stt-callbacks", DISPATCH_QUEUE_SERIAL);
        if (queue == nil || callbackQueue == nil) {
            return NULL;
        }
        dispatch_queue_set_specific(
            callbackQueue,
            &kCallbackQueueKey,
            (__bridge void *)callbackQueue,
            NULL
        );
        state.ctx = ctx;
        state.cb = cb;
        state.queue = queue;
        state.callbackQueue = callbackQueue;
        state.destroyed = NO;
        state.activeGeneration = 0;
        state.isListening = NO;
        state.finalDelivered = NO;
        state.tapInstalled = NO;
        return (void *)CFBridgingRetain(state);
    }
}

void ad_stt_destroy(void *handle) {
    if (handle == NULL) {
        return;
    }
    @autoreleasepool {
        ADSttState *state = (__bridge ADSttState *)handle;
        dispatch_queue_t queue = state.queue;
        dispatch_queue_t callbackQueue = state.callbackQueue;
        dispatch_sync(queue, ^{
            state.destroyed = YES;
            ad_stt_cleanup_locked(state);
            state.cb = NULL;
            state.ctx = NULL;
        });
        if (callbackQueue != nil &&
            dispatch_get_specific(&kCallbackQueueKey) != (__bridge void *)callbackQueue) {
            dispatch_sync(callbackQueue, ^{});
        }
        (void)CFBridgingRelease(handle);
    }
}

int32_t ad_stt_permission_status(void) {
    @autoreleasepool {
        AVAuthorizationStatus mic = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
        SFSpeechRecognizerAuthorizationStatus speech = [SFSpeechRecognizer authorizationStatus];

        if (mic == AVAuthorizationStatusRestricted ||
            speech == SFSpeechRecognizerAuthorizationStatusRestricted) {
            return AD_STT_PERM_RESTRICTED;
        }
        if (mic == AVAuthorizationStatusDenied) {
            return AD_STT_PERM_MIC_DENIED;
        }
        if (speech == SFSpeechRecognizerAuthorizationStatusDenied) {
            return AD_STT_PERM_SPEECH_DENIED;
        }
        if (mic == AVAuthorizationStatusAuthorized &&
            speech == SFSpeechRecognizerAuthorizationStatusAuthorized) {
            return AD_STT_PERM_AUTHORIZED;
        }
        if (mic == AVAuthorizationStatusNotDetermined ||
            speech == SFSpeechRecognizerAuthorizationStatusNotDetermined) {
            return AD_STT_PERM_NOT_DETERMINED;
        }
        return AD_STT_PERM_UNAVAILABLE;
    }
}

void ad_stt_request_permissions(void *handle, uint64_t generation) {
    if (handle == NULL) {
        return;
    }
    @autoreleasepool {
        ADSttState *state = (__bridge ADSttState *)handle;
        __weak ADSttState *weakState = state;

        void (^emitPermission)(void) = ^{
            ADSttState *strongState = weakState;
            if (strongState == nil) {
                return;
            }
            int32_t status = ad_stt_permission_status();
            dispatch_async(strongState.queue, ^{
                if (strongState.destroyed) {
                    return;
                }
                ad_stt_emit_locked(strongState, generation, AD_STT_EVENT_PERMISSION, status, NULL);
            });
        };

        void (^requestSpeech)(void) = ^{
            if (weakState == nil) {
                return;
            }
            SFSpeechRecognizerAuthorizationStatus speech = [SFSpeechRecognizer authorizationStatus];
            if (speech != SFSpeechRecognizerAuthorizationStatusNotDetermined) {
                emitPermission();
                return;
            }
            [SFSpeechRecognizer requestAuthorization:^(SFSpeechRecognizerAuthorizationStatus newStatus) {
                (void)newStatus;
                emitPermission();
            }];
        };

        AVAuthorizationStatus mic = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
        if (mic == AVAuthorizationStatusNotDetermined) {
            [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio
                                     completionHandler:^(BOOL granted) {
                                         if (granted) {
                                             requestSpeech();
                                         } else {
                                             emitPermission();
                                         }
                                     }];
        } else if (mic == AVAuthorizationStatusAuthorized) {
            requestSpeech();
        } else {
            emitPermission();
        }
    }
}

int32_t ad_stt_start(void *handle, uint64_t generation, const char *locale_utf8) {
    if (handle == NULL || locale_utf8 == NULL) {
        return -1;
    }
    @autoreleasepool {
        NSString *localeId = [NSString stringWithUTF8String:locale_utf8];
        if (localeId == nil || localeId.length == 0) {
            return -1;
        }

        ADSttState *state = (__bridge ADSttState *)handle;
        __block int32_t rc = 0;

        dispatch_sync(state.queue, ^{
            if (state.destroyed) {
                rc = -1;
                return;
            }

            if (state.isListening) {
                uint64_t prevGen = state.activeGeneration;
                ad_stt_cleanup_locked(state);
                if (prevGen != generation) {
                    ad_stt_emit_locked(state, prevGen, AD_STT_EVENT_STOPPED, 0, NULL);
                }
            } else if (state.audioEngine != nil ||
                       state.recognitionTask != nil ||
                       state.recognitionRequest != nil) {
                ad_stt_cleanup_locked(state);
            }

            if (ad_stt_permission_status() != AD_STT_PERM_AUTHORIZED) {
                rc = -2;
                return;
            }

            NSLocale *locale = [NSLocale localeWithLocaleIdentifier:localeId];
            SFSpeechRecognizer *recognizer = [[SFSpeechRecognizer alloc] initWithLocale:locale];
            if (recognizer == nil || !recognizer.isAvailable) {
                rc = -3;
                return;
            }

            SFSpeechAudioBufferRecognitionRequest *request =
                [[SFSpeechAudioBufferRecognitionRequest alloc] init];
            if (request == nil) {
                rc = -3;
                return;
            }
            request.shouldReportPartialResults = YES;
            if (@available(macOS 10.15, *)) {
                request.requiresOnDeviceRecognition = recognizer.supportsOnDeviceRecognition;
            }

            AVAudioEngine *engine = [[AVAudioEngine alloc] init];
            if (engine == nil) {
                rc = -4;
                return;
            }

            state.speechRecognizer = recognizer;
            state.recognitionRequest = request;
            state.audioEngine = engine;
            state.tapInstalled = NO;

            AVAudioInputNode *inputNode = nil;
            AVAudioFormat *recordingFormat = nil;
            @try {
                inputNode = engine.inputNode;
                recordingFormat = [inputNode outputFormatForBus:0];
            } @catch (NSException *ex) {
                (void)ex;
                ad_stt_cleanup_locked(state);
                rc = -4;
                return;
            }

            if (inputNode == nil || recordingFormat == nil ||
                recordingFormat.sampleRate <= 0.0 || recordingFormat.channelCount == 0) {
                ad_stt_cleanup_locked(state);
                rc = -4;
                return;
            }

            SFSpeechAudioBufferRecognitionRequest *capturedRequest = request;
            @try {
                [inputNode installTapOnBus:0
                                bufferSize:1024
                                    format:recordingFormat
                                     block:^(AVAudioPCMBuffer *buffer, AVAudioTime *when) {
                                         (void)when;
                                         if (buffer != nil) {
                                             [capturedRequest appendAudioPCMBuffer:buffer];
                                         }
                                     }];
                state.tapInstalled = YES;
                [engine prepare];
                NSError *startError = nil;
                BOOL started = [engine startAndReturnError:&startError];
                if (!started || startError != nil) {
                    ad_stt_cleanup_locked(state);
                    rc = -5;
                    return;
                }
            } @catch (NSException *ex) {
                (void)ex;
                ad_stt_cleanup_locked(state);
                rc = -5;
                return;
            }

            state.activeGeneration = generation;
            state.finalDelivered = NO;
            state.lastTranscript = nil;
            state.isListening = YES;

            __weak ADSttState *weakState = state;
            uint64_t taskGen = generation;
            SFSpeechRecognitionTask *task =
                [recognizer recognitionTaskWithRequest:request
                                         resultHandler:^(SFSpeechRecognitionResult *result, NSError *error) {
                                             ADSttState *strongState = weakState;
                                             if (strongState == nil) {
                                                 return;
                                             }
                                             NSString *transcript = nil;
                                             BOOL isFinal = NO;
                                             if (result != nil) {
                                                 transcript = [result.bestTranscription.formattedString copy];
                                                 isFinal = result.isFinal;
                                             }
                                             NSString *errMessage = nil;
                                             if (error != nil) {
                                                 errMessage = [error.localizedDescription copy];
                                             }

                                             dispatch_async(strongState.queue, ^{
                                                 if (strongState.destroyed || !strongState.isListening ||
                                                     strongState.activeGeneration != taskGen) {
                                                     return;
                                                 }

                                                 if (transcript != nil && transcript.length > 0) {
                                                     strongState.lastTranscript = transcript;
                                                     if (isFinal) {
                                                         if (!strongState.finalDelivered) {
                                                             strongState.finalDelivered = YES;
                                                             ad_stt_emit_locked(
                                                                 strongState,
                                                                 taskGen,
                                                                 AD_STT_EVENT_FINAL,
                                                                 0,
                                                                 transcript
                                                             );
                                                         }
                                                     } else if (!strongState.finalDelivered) {
                                                         ad_stt_emit_locked(
                                                             strongState,
                                                             taskGen,
                                                             AD_STT_EVENT_INTERIM,
                                                             0,
                                                             transcript
                                                         );
                                                     }
                                                 }

                                                 if (error != nil || isFinal) {
                                                     if (error != nil && !strongState.finalDelivered) {
                                                         NSString *msg = (errMessage != nil && errMessage.length > 0)
                                                             ? errMessage
                                                             : @"Speech recognition failed.";
                                                         ad_stt_emit_locked(
                                                             strongState,
                                                             taskGen,
                                                             AD_STT_EVENT_ERROR,
                                                             0,
                                                             msg
                                                         );
                                                     }
                                                     ad_stt_cleanup_locked(strongState);
                                                     ad_stt_emit_locked(
                                                         strongState,
                                                         taskGen,
                                                         AD_STT_EVENT_STOPPED,
                                                         0,
                                                         NULL
                                                     );
                                                 }
                                             });
                                         }];

            if (task == nil) {
                ad_stt_cleanup_locked(state);
                rc = -5;
                return;
            }
            state.recognitionTask = task;
        });

        return rc;
    }
}

void ad_stt_stop(void *handle, uint64_t generation, int32_t discard_result) {
    if (handle == NULL) {
        return;
    }
    @autoreleasepool {
        ADSttState *state = (__bridge ADSttState *)handle;
        dispatch_sync(state.queue, ^{
            if (state.destroyed || !state.isListening) {
                return;
            }
            uint64_t activeGen = state.activeGeneration;
            if (generation != 0 && generation != activeGen) {
                return;
            }
            if (discard_result == 0 && !state.finalDelivered && state.lastTranscript.length > 0) {
                NSString *finalText = [state.lastTranscript copy];
                state.finalDelivered = YES;
                ad_stt_emit_locked(state, activeGen, AD_STT_EVENT_FINAL, 0, finalText);
            }
            ad_stt_cleanup_locked(state);
            ad_stt_emit_locked(state, activeGen, AD_STT_EVENT_STOPPED, 0, NULL);
        });
    }
}
