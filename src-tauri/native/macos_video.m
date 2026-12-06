#import <CoreFoundation/CoreFoundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreImage/CoreImage.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <VideoToolbox/VideoToolbox.h>

#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef void (*DidactumJpegFrameCallback)(
    void *ctx,
    const uint8_t *jpeg,
    size_t len,
    uint32_t width,
    uint32_t height
);

static const double kDidactumMaxDecodeFps = 15.0;
static const float kDidactumDefaultJpegQuality = 0.80f;
static const CGFloat kDidactumMaxDecodedDim = 1920.0;

static uint64_t didactum_monotonic_ns(void) {
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
}

@interface DidactumH264DecoderObj : NSObject {
@public
    DidactumJpegFrameCallback _callback;
    void *_callbackCtx;
    uint64_t _minIntervalNs;
    uint64_t _lastEmitNs;
    float _jpegQuality;

    NSMutableArray<NSData *> *_spsList;
    NSMutableArray<NSData *> *_ppsList;
    BOOL _paramsChanged;
    BOOL _decodeFailed;
    uint32_t _consecutiveDecodeFailures;
    int64_t _frameIndex;

    CVPixelBufferRef _pendingBuffer;
    CMVideoFormatDescriptionRef _formatDesc;
    VTDecompressionSessionRef _session;
    CIContext *_ciContext;
}

- (instancetype)initWithCallback:(DidactumJpegFrameCallback)cb
                             ctx:(void *)ctx
                          maxFps:(double)maxFps
                     jpegQuality:(float)jpegQuality;
- (int32_t)pushAnnexB:(const uint8_t *)data length:(size_t)len;
- (void)flushPending;
- (void)teardownSession;
- (void)handleDecodedPixelBuffer:(CVImageBufferRef)imageBuffer
                          status:(OSStatus)status
                       infoFlags:(VTDecodeInfoFlags)infoFlags;
@end

static void didactum_vt_decompression_callback(
    void *decompressionOutputRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTDecodeInfoFlags infoFlags,
    CVImageBufferRef imageBuffer,
    CMTime presentationTimeStamp,
    CMTime presentationDuration
) {
    (void)sourceFrameRefCon;
    (void)presentationTimeStamp;
    (void)presentationDuration;
    if (decompressionOutputRefCon == NULL) {
        return;
    }
    DidactumH264DecoderObj *decoder = (__bridge DidactumH264DecoderObj *)decompressionOutputRefCon;
    [decoder handleDecodedPixelBuffer:imageBuffer status:status infoFlags:infoFlags];
}

@implementation DidactumH264DecoderObj

- (instancetype)initWithCallback:(DidactumJpegFrameCallback)cb
                             ctx:(void *)ctx
                          maxFps:(double)maxFps
                     jpegQuality:(float)jpegQuality {
    self = [super init];
    if (self != nil) {
        _callback = cb;
        _callbackCtx = ctx;

        double clampedFps = maxFps;
        if (!(clampedFps > 0.0) || clampedFps > kDidactumMaxDecodeFps) {
            clampedFps = kDidactumMaxDecodeFps;
        }
        _minIntervalNs = (uint64_t)(1000000000.0 / clampedFps);
        _lastEmitNs = 0;

        if (!(jpegQuality > 0.05f && jpegQuality <= 1.0f)) {
            _jpegQuality = kDidactumDefaultJpegQuality;
        } else {
            _jpegQuality = jpegQuality;
        }

        _spsList = [NSMutableArray array];
        _ppsList = [NSMutableArray array];
        _paramsChanged = NO;
        _decodeFailed = NO;
        _consecutiveDecodeFailures = 0;
        _frameIndex = 0;
        _pendingBuffer = NULL;
        _formatDesc = NULL;
        _session = NULL;
        _ciContext = nil;
    }
    return self;
}

- (void)clearPendingBuffer {
    if (_pendingBuffer != NULL) {
        CVPixelBufferRelease(_pendingBuffer);
        _pendingBuffer = NULL;
    }
}

- (void)teardownSession {
    [self clearPendingBuffer];
    if (_session != NULL) {
        VTDecompressionSessionWaitForAsynchronousFrames(_session);
        VTDecompressionSessionInvalidate(_session);
        CFRelease(_session);
        _session = NULL;
    }
    if (_formatDesc != NULL) {
        CFRelease(_formatDesc);
        _formatDesc = NULL;
    }
}

- (void)dealloc {
    [self teardownSession];
    _ciContext = nil;
    _spsList = nil;
    _ppsList = nil;
}

- (BOOL)ensureSessionReady {
    if (!_paramsChanged && _session != NULL && _formatDesc != NULL) {
        return YES;
    }
    if (_spsList.count == 0 || _ppsList.count == 0) {
        return NO;
    }

    [self teardownSession];

    NSUInteger spsCount = MIN(_spsList.count, (NSUInteger)8);
    NSUInteger ppsCount = MIN(_ppsList.count, (NSUInteger)8);
    size_t totalParams = (size_t)(spsCount + ppsCount);
    const uint8_t *paramPtrs[16];
    size_t paramSizes[16];
    size_t idx = 0;
    for (NSUInteger i = 0; i < spsCount; i++) {
        NSData *d = _spsList[i];
        paramPtrs[idx] = (const uint8_t *)d.bytes;
        paramSizes[idx] = (size_t)d.length;
        idx++;
    }
    for (NSUInteger i = 0; i < ppsCount; i++) {
        NSData *d = _ppsList[i];
        paramPtrs[idx] = (const uint8_t *)d.bytes;
        paramSizes[idx] = (size_t)d.length;
        idx++;
    }

    CMVideoFormatDescriptionRef fmt = NULL;
    OSStatus fmtStatus = CMVideoFormatDescriptionCreateFromH264ParameterSets(
        kCFAllocatorDefault,
        totalParams,
        paramPtrs,
        paramSizes,
        4,
        &fmt
    );
    if (fmtStatus != noErr || fmt == NULL) {
        if (fmt != NULL) {
            CFRelease(fmt);
        }
        return NO;
    }

    NSDictionary *destAttrs = @{
        (NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
        (NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{},
    };

    VTDecompressionOutputCallbackRecord cbRecord;
    cbRecord.decompressionOutputCallback = didactum_vt_decompression_callback;
    cbRecord.decompressionOutputRefCon = (__bridge void *)self;

    VTDecompressionSessionRef session = NULL;
    OSStatus sessStatus = VTDecompressionSessionCreate(
        kCFAllocatorDefault,
        fmt,
        NULL,
        (__bridge CFDictionaryRef)destAttrs,
        &cbRecord,
        &session
    );
    if (sessStatus != noErr || session == NULL) {
        CFRelease(fmt);
        if (session != NULL) {
            CFRelease(session);
        }
        return NO;
    }

    VTSessionSetProperty(session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);

    _formatDesc = fmt;
    _session = session;
    _paramsChanged = NO;
    return YES;
}

- (void)emitPixelBuffer:(CVImageBufferRef)imageBuffer nowNs:(uint64_t)nowNs {
    if (imageBuffer == NULL || _callback == NULL) {
        return;
    }
    @autoreleasepool {
        size_t width = CVPixelBufferGetWidth(imageBuffer);
        size_t height = CVPixelBufferGetHeight(imageBuffer);
        if (width == 0 || height == 0 || width > UINT32_MAX || height > UINT32_MAX) {
            return;
        }

        if (_ciContext == nil) {
            _ciContext = [CIContext contextWithOptions:@{
                kCIContextUseSoftwareRenderer : @NO,
            }];
            if (_ciContext == nil) {
                _ciContext = [CIContext context];
            }
        }
        if (_ciContext == nil) {
            return;
        }

        CIImage *ciImage = [CIImage imageWithCVPixelBuffer:imageBuffer];
        if (ciImage == nil) {
            return;
        }

        size_t outWidth = width;
        size_t outHeight = height;
        CIImage *renderImage = ciImage;
        size_t maxSide = width > height ? width : height;
        if ((CGFloat)maxSide > kDidactumMaxDecodedDim) {
            CGFloat scale = kDidactumMaxDecodedDim / (CGFloat)maxSide;
            renderImage = [ciImage imageByApplyingTransform:CGAffineTransformMakeScale(scale, scale)];
            outWidth = (size_t)llround((double)width * (double)scale);
            outHeight = (size_t)llround((double)height * (double)scale);
            if (outWidth == 0) {
                outWidth = 1;
            }
            if (outHeight == 0) {
                outHeight = 1;
            }
        }

        CGRect rect = CGRectMake(0.0, 0.0, (CGFloat)outWidth, (CGFloat)outHeight);
        CGImageRef cgImage = [_ciContext createCGImage:renderImage fromRect:rect];
        if (cgImage == NULL) {
            return;
        }

        NSMutableData *jpegData = [NSMutableData data];
        CGImageDestinationRef dest = CGImageDestinationCreateWithData(
            (__bridge CFMutableDataRef)jpegData,
            CFSTR("public.jpeg"),
            1,
            NULL
        );
        if (dest == NULL) {
            CGImageRelease(cgImage);
            return;
        }

        NSDictionary *props = @{
            (NSString *)kCGImageDestinationLossyCompressionQuality : @(_jpegQuality),
        };
        CGImageDestinationAddImage(dest, cgImage, (__bridge CFDictionaryRef)props);
        BOOL finalized = CGImageDestinationFinalize(dest);
        CFRelease(dest);
        CGImageRelease(cgImage);

        if (finalized && jpegData.length > 0) {
            _lastEmitNs = nowNs;
            _callback(
                _callbackCtx,
                (const uint8_t *)jpegData.bytes,
                (size_t)jpegData.length,
                (uint32_t)outWidth,
                (uint32_t)outHeight
            );
        }
    }
}

- (void)flushPending {
    if (_pendingBuffer == NULL || _callback == NULL) {
        return;
    }
    uint64_t nowNs = didactum_monotonic_ns();
    if (_lastEmitNs != 0 && nowNs >= _lastEmitNs && (nowNs - _lastEmitNs) < _minIntervalNs) {
        return;
    }
    CVPixelBufferRef buf = _pendingBuffer;
    _pendingBuffer = NULL;
    [self emitPixelBuffer:buf nowNs:nowNs];
    CVPixelBufferRelease(buf);
}

- (void)handleDecodedPixelBuffer:(CVImageBufferRef)imageBuffer
                          status:(OSStatus)status
                       infoFlags:(VTDecodeInfoFlags)infoFlags {
    if (status != noErr) {
        _decodeFailed = YES;
        return;
    }
    if (imageBuffer == NULL || _callback == NULL) {
        return;
    }
    if ((infoFlags & kVTDecodeInfo_FrameDropped) != 0) {
        return;
    }

    uint64_t nowNs = didactum_monotonic_ns();
    if (_lastEmitNs != 0 && nowNs >= _lastEmitNs && (nowNs - _lastEmitNs) < _minIntervalNs) {
        // Retain the latest throttled frame for trailing-edge flush so resting iOS 60 Hz burst
        // frames are NEVER permanently dropped.
        CVPixelBufferRetain(imageBuffer);
        if (_pendingBuffer != NULL) {
            CVPixelBufferRelease(_pendingBuffer);
        }
        _pendingBuffer = imageBuffer;
        return;
    }

    [self clearPendingBuffer];
    [self emitPixelBuffer:imageBuffer nowNs:nowNs];
}

static BOOL didactum_find_start_code(
    const uint8_t *data,
    size_t len,
    size_t from,
    size_t *outPos,
    size_t *outPrefixLen
) {
    if (len < 3 || from >= len) {
        return NO;
    }
    for (size_t i = from; i + 2 < len; i++) {
        if (data[i] == 0x00 && data[i + 1] == 0x00) {
            if (i + 3 < len && data[i + 2] == 0x00 && data[i + 3] == 0x01) {
                *outPos = i;
                *outPrefixLen = 4;
                return YES;
            }
            if (data[i + 2] == 0x01) {
                *outPos = i;
                *outPrefixLen = 3;
                return YES;
            }
        }
    }
    return NO;
}

- (int32_t)pushAnnexB:(const uint8_t *)data length:(size_t)len {
    if (data == NULL || len < 4) {
        return 0;
    }

    @autoreleasepool {
        NSMutableData *avccSlices = nil;
        size_t pos = 0;
        size_t startPos = 0;
        size_t prefixLen = 0;

        if (!didactum_find_start_code(data, len, 0, &startPos, &prefixLen)) {
            return 0;
        }
        pos = startPos + prefixLen;

        while (pos < len) {
            size_t nextPos = len;
            size_t nextPrefix = 0;
            BOOL hasNext = didactum_find_start_code(data, len, pos, &nextPos, &nextPrefix);
            size_t nalEnd = hasNext ? nextPos : len;

            if (nalEnd > pos) {
                const uint8_t *nalBytes = data + pos;
                size_t nalLen = nalEnd - pos;
                uint8_t nalType = nalBytes[0] & 0x1F;

                if (nalType == 7) {
                    NSData *candidate = [NSData dataWithBytes:nalBytes length:nalLen];
                    if (![_spsList containsObject:candidate]) {
                        if (_spsList.count >= 8) {
                            [_spsList removeAllObjects];
                        }
                        [_spsList addObject:candidate];
                        _paramsChanged = YES;
                    }
                } else if (nalType == 8) {
                    NSData *candidate = [NSData dataWithBytes:nalBytes length:nalLen];
                    if (![_ppsList containsObject:candidate]) {
                        if (_ppsList.count >= 8) {
                            [_ppsList removeAllObjects];
                        }
                        [_ppsList addObject:candidate];
                        _paramsChanged = YES;
                    }
                } else if (nalType == 1 || nalType == 5) {
                    if (nalLen <= UINT32_MAX) {
                        if (avccSlices == nil) {
                            avccSlices = [NSMutableData dataWithCapacity:nalLen + 4];
                        }
                        uint32_t beLen = CFSwapInt32HostToBig((uint32_t)nalLen);
                        [avccSlices appendBytes:&beLen length:4];
                        [avccSlices appendBytes:nalBytes length:nalLen];
                    }
                }
            }

            if (!hasNext) {
                break;
            }
            pos = nextPos + nextPrefix;
        }

        if (_paramsChanged && _spsList.count > 0 && _ppsList.count > 0) {
            [self ensureSessionReady];
        }

        if (avccSlices == nil || avccSlices.length == 0) {
            return 0;
        }

        if (![self ensureSessionReady]) {
            return (int32_t)kVTVideoDecoderBadDataErr;
        }

        size_t avccLen = (size_t)avccSlices.length;
        CMBlockBufferRef blockBuf = NULL;
        OSStatus blockStatus = CMBlockBufferCreateWithMemoryBlock(
            kCFAllocatorDefault,
            NULL,
            avccLen,
            kCFAllocatorDefault,
            NULL,
            0,
            avccLen,
            0,
            &blockBuf
        );
        if (blockStatus != noErr || blockBuf == NULL) {
            if (blockBuf != NULL) {
                CFRelease(blockBuf);
            }
            return (int32_t)blockStatus;
        }

        OSStatus copyStatus = CMBlockBufferReplaceDataBytes(
            avccSlices.bytes,
            blockBuf,
            0,
            avccLen
        );
        if (copyStatus != noErr) {
            CFRelease(blockBuf);
            return (int32_t)copyStatus;
        }

        size_t sampleSize = avccLen;
        CMSampleTimingInfo timing;
        timing.duration = CMTimeMake(1, 60);
        timing.presentationTimeStamp = CMTimeMake(++_frameIndex, 60);
        timing.decodeTimeStamp = kCMTimeInvalid;

        CMSampleBufferRef sampleBuf = NULL;
        OSStatus sampleStatus = CMSampleBufferCreateReady(
            kCFAllocatorDefault,
            blockBuf,
            _formatDesc,
            1,
            1,
            &timing,
            1,
            &sampleSize,
            &sampleBuf
        );
        CFRelease(blockBuf);
        if (sampleStatus != noErr || sampleBuf == NULL) {
            if (sampleBuf != NULL) {
                CFRelease(sampleBuf);
            }
            return (int32_t)sampleStatus;
        }

        _decodeFailed = NO;
        VTDecodeInfoFlags infoFlags = 0;
        // Synchronous decode (`decodeFlags = 0`): invokes the output callback on this thread
        // before returning, eliminating use-after-free races on teardown.
        OSStatus decodeStatus = VTDecompressionSessionDecodeFrame(
            _session,
            sampleBuf,
            0,
            NULL,
            &infoFlags
        );
        CFRelease(sampleBuf);

        if (decodeStatus != noErr || _decodeFailed) {
            _decodeFailed = NO;
            _consecutiveDecodeFailures += 1;
            BOOL fatalSessionErr =
                (decodeStatus == kVTInvalidSessionErr) ||
                (decodeStatus == kVTVideoDecoderMalfunctionErr);
            // Keep the live hardware DPB intact across isolated transient P-frame errors;
            // only tear down and recreate on fatal session errors or sustained failure.
            if (fatalSessionErr || _consecutiveDecodeFailures >= 5) {
                _consecutiveDecodeFailures = 0;
                [self teardownSession];
                _paramsChanged = YES;
            }
        } else {
            _consecutiveDecodeFailures = 0;
        }

        return (int32_t)decodeStatus;
    }
}

@end

void *didactum_h264_decoder_create(
    DidactumJpegFrameCallback cb,
    void *ctx,
    double max_fps,
    float jpeg_quality
) {
    @autoreleasepool {
        DidactumH264DecoderObj *obj = [[DidactumH264DecoderObj alloc]
            initWithCallback:cb
                         ctx:ctx
                      maxFps:max_fps
                 jpegQuality:jpeg_quality];
        if (obj == nil) {
            return NULL;
        }
        return (__bridge_retained void *)obj;
    }
}

int32_t didactum_h264_decoder_push_annexb(
    void *decoder_ptr,
    const uint8_t *data,
    size_t len
) {
    if (decoder_ptr == NULL || data == NULL || len == 0) {
        return 0;
    }
    DidactumH264DecoderObj *obj = (__bridge DidactumH264DecoderObj *)decoder_ptr;
    return [obj pushAnnexB:data length:len];
}

void didactum_h264_decoder_flush_pending(void *decoder_ptr) {
    if (decoder_ptr == NULL) {
        return;
    }
    DidactumH264DecoderObj *obj = (__bridge DidactumH264DecoderObj *)decoder_ptr;
    [obj flushPending];
}

void didactum_h264_decoder_destroy(void *decoder_ptr) {
    if (decoder_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        DidactumH264DecoderObj *obj = (__bridge_transfer DidactumH264DecoderObj *)decoder_ptr;
        [obj teardownSession];
        obj->_callback = NULL;
        obj->_callbackCtx = NULL;
        obj = nil;
    }
}
