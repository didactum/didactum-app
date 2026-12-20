#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>
#import <CoreFoundation/CoreFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

// Native macOS MP4 Video + Audio Exporter (AVFoundation + CoreMedia + CoreVideo + AudioToolbox).
// 100% system frameworks, zero ffmpeg, zero Xcode.app, ARC clean, macOS 14-27 warning-free.
//
// Codec enum:
//   0 = H.264 (AVVideoCodecTypeH264)
//   1 = HEVC  (AVVideoCodecTypeHEVC)

enum {
    DidactumVideoCodecH264 = 0,
    DidactumVideoCodecHEVC = 1,
};

static const size_t kDidactumAudioChunkFrames = 1024;
static const int kDidactumReadyMaxWaitIters = 5000; // up to ~5s (1 ms sleep per iter)

static void didactum_write_err(char *err_buf, size_t err_buf_len, const char *msg) {
    if (err_buf == NULL || err_buf_len == 0) {
        return;
    }
    if (msg == NULL) {
        err_buf[0] = '\0';
        return;
    }
    snprintf(err_buf, err_buf_len, "%s", msg);
}

static void didactum_write_nserror(
    char *err_buf,
    size_t err_buf_len,
    const char *prefix,
    NSError *error
) {
    if (err_buf == NULL || err_buf_len == 0) {
        return;
    }
    if (error != nil && error.localizedDescription != nil) {
        snprintf(
            err_buf,
            err_buf_len,
            "%s: %s (code %ld)",
            prefix != NULL ? prefix : "export error",
            error.localizedDescription.UTF8String,
            (long)error.code
        );
    } else {
        snprintf(err_buf, err_buf_len, "%s", prefix != NULL ? prefix : "export error");
    }
}

// Suppress macOS 27.0 deprecation warnings for AVAssetWriterInputPixelBufferAdaptor,
// expectsMediaDataInRealTime, isReadyForMoreMediaData, and appendSampleBuffer: so the same
// implementation builds cleanly with -Wall -Wextra -Werror across macOS 14 through macOS 27.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"

@interface DidactumVideoExporterObj : NSObject {
@public
    AVAssetWriter *_writer;
    AVAssetWriterInput *_videoInput;
    AVAssetWriterInputPixelBufferAdaptor *_pixelAdaptor;
    AVAssetWriterInput *_audioInput;
    CMAudioFormatDescriptionRef _audioFormatDesc;

    uint32_t _width;
    uint32_t _height;
    uint32_t _fps;
    uint32_t _audioSampleRate;
    uint32_t _audioChannels;
    int64_t _videoFrameIndex;
    int64_t _audioFramesWritten;
    BOOL _hasAudio;
    BOOL _started;
    BOOL _finished;
}

- (instancetype)initWithPath:(NSString *)path
                       width:(uint32_t)width
                      height:(uint32_t)height
                         fps:(uint32_t)fps
                       codec:(int32_t)codec
                videoBitrate:(uint32_t)videoBitrate
             audioSampleRate:(uint32_t)audioSampleRate
               audioChannels:(uint32_t)audioChannels
                audioBitrate:(uint32_t)audioBitrate
                      errBuf:(char *)errBuf
                   errBufLen:(size_t)errBufLen;

- (int32_t)appendRgbaFrame:(const uint8_t *)rgba
                    length:(size_t)len
                    errBuf:(char *)errBuf
                 errBufLen:(size_t)errBufLen;

- (int32_t)appendAudioF32:(const float *)pcm
               frameCount:(size_t)frameCount
                   errBuf:(char *)errBuf
                errBufLen:(size_t)errBufLen;

- (int32_t)finishWithErrBuf:(char *)errBuf errBufLen:(size_t)errBufLen;
- (void)cancelIfNeeded;
@end

@implementation DidactumVideoExporterObj

- (instancetype)initWithPath:(NSString *)path
                       width:(uint32_t)width
                      height:(uint32_t)height
                         fps:(uint32_t)fps
                       codec:(int32_t)codec
                videoBitrate:(uint32_t)videoBitrate
             audioSampleRate:(uint32_t)audioSampleRate
               audioChannels:(uint32_t)audioChannels
                audioBitrate:(uint32_t)audioBitrate
                      errBuf:(char *)errBuf
                   errBufLen:(size_t)errBufLen {
    self = [super init];
    if (self == nil) {
        didactum_write_err(errBuf, errBufLen, "failed to allocate exporter object");
        return nil;
    }

    _audioFormatDesc = NULL;
    _width = width;
    _height = height;
    _fps = fps;
    _audioSampleRate = audioSampleRate;
    _audioChannels = audioChannels;
    _videoFrameIndex = 0;
    _audioFramesWritten = 0;
    _hasAudio = (audioSampleRate > 0);
    _started = NO;
    _finished = NO;

    if (width < 16 || height < 16 || (width % 2) != 0 || (height % 2) != 0) {
        didactum_write_err(errBuf, errBufLen, "video width and height must be even and >= 16");
        return nil;
    }
    if (fps == 0 || fps > 240) {
        didactum_write_err(errBuf, errBufLen, "video fps must be in 1..240");
        return nil;
    }

    AVVideoCodecType codecType = nil;
    if (codec == DidactumVideoCodecH264) {
        codecType = AVVideoCodecTypeH264;
    } else if (codec == DidactumVideoCodecHEVC) {
        codecType = AVVideoCodecTypeHEVC;
    } else {
        didactum_write_err(errBuf, errBufLen, "unsupported video codec (expected 0=H.264 or 1=HEVC)");
        return nil;
    }

    if (_hasAudio) {
        if (audioSampleRate < 8000 || audioSampleRate > 192000) {
            didactum_write_err(errBuf, errBufLen, "audio sample rate must be in 8000..192000");
            return nil;
        }
        if (audioChannels != 1 && audioChannels != 2) {
            didactum_write_err(errBuf, errBufLen, "audio channels must be 1 (mono) or 2 (stereo)");
            return nil;
        }
    }

    NSURL *outputURL = [NSURL fileURLWithPath:path];
    NSFileManager *fm = [NSFileManager defaultManager];
    if ([fm fileExistsAtPath:path]) {
        NSError *rmErr = nil;
        if (![fm removeItemAtURL:outputURL error:&rmErr]) {
            didactum_write_nserror(errBuf, errBufLen, "failed to remove existing output file", rmErr);
            return nil;
        }
    }

    NSError *writerErr = nil;
    _writer = [AVAssetWriter assetWriterWithURL:outputURL fileType:AVFileTypeMPEG4 error:&writerErr];
    if (_writer == nil) {
        didactum_write_nserror(errBuf, errBufLen, "AVAssetWriter init failed", writerErr);
        return nil;
    }
    _writer.shouldOptimizeForNetworkUse = YES;

    uint32_t effectiveVideoBitrate = videoBitrate;
    if (effectiveVideoBitrate == 0) {
        double est = (double)width * (double)height * (double)fps * 0.15;
        if (est < 500000.0) {
            est = 500000.0;
        } else if (est > 25000000.0) {
            est = 25000000.0;
        }
        effectiveVideoBitrate = (uint32_t)est;
    }

    NSDictionary *compressionProps = @{
        AVVideoAverageBitRateKey: @(effectiveVideoBitrate),
        AVVideoMaxKeyFrameIntervalKey: @(fps * 2),
        AVVideoExpectedSourceFrameRateKey: @(fps),
    };
    NSDictionary *videoSettings = @{
        AVVideoCodecKey: codecType,
        AVVideoWidthKey: @(width),
        AVVideoHeightKey: @(height),
        AVVideoCompressionPropertiesKey: compressionProps,
    };

    _videoInput = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo
                                                     outputSettings:videoSettings];
    _videoInput.expectsMediaDataInRealTime = NO;

    NSDictionary *pixelAttrs = @{
        (NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA),
        (NSString *)kCVPixelBufferWidthKey: @(width),
        (NSString *)kCVPixelBufferHeightKey: @(height),
        (NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
    };
    _pixelAdaptor = [AVAssetWriterInputPixelBufferAdaptor
        assetWriterInputPixelBufferAdaptorWithAssetWriterInput:_videoInput
                                   sourcePixelBufferAttributes:pixelAttrs];

    if (![_writer canAddInput:_videoInput]) {
        didactum_write_err(errBuf, errBufLen, "AVAssetWriter cannot add video input");
        return nil;
    }
    [_writer addInput:_videoInput];

    if (_hasAudio) {
        AudioStreamBasicDescription asbd;
        memset(&asbd, 0, sizeof(asbd));
        asbd.mSampleRate = (Float64)audioSampleRate;
        asbd.mFormatID = kAudioFormatLinearPCM;
        asbd.mFormatFlags = kLinearPCMFormatFlagIsFloat | kLinearPCMFormatFlagIsPacked;
        asbd.mFramesPerPacket = 1;
        asbd.mChannelsPerFrame = audioChannels;
        asbd.mBitsPerChannel = 32;
        asbd.mBytesPerFrame = (UInt32)(sizeof(float) * audioChannels);
        asbd.mBytesPerPacket = asbd.mBytesPerFrame;

        OSStatus fmtStatus = CMAudioFormatDescriptionCreate(
            kCFAllocatorDefault,
            &asbd,
            0,
            NULL,
            0,
            NULL,
            NULL,
            &_audioFormatDesc
        );
        if (fmtStatus != noErr || _audioFormatDesc == NULL) {
            didactum_write_err(errBuf, errBufLen, "CMAudioFormatDescriptionCreate failed");
            return nil;
        }

        uint32_t effectiveAudioBitrate = audioBitrate;
        if (effectiveAudioBitrate == 0) {
            effectiveAudioBitrate = (audioChannels == 1) ? 96000 : 128000;
        }

        NSDictionary *audioSettings = @{
            AVFormatIDKey: @(kAudioFormatMPEG4AAC),
            AVSampleRateKey: @(audioSampleRate),
            AVNumberOfChannelsKey: @(audioChannels),
            AVEncoderBitRateKey: @(effectiveAudioBitrate),
        };
        _audioInput = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeAudio
                                                         outputSettings:audioSettings
                                                       sourceFormatHint:_audioFormatDesc];
        _audioInput.expectsMediaDataInRealTime = NO;

        if (![_writer canAddInput:_audioInput]) {
            didactum_write_err(errBuf, errBufLen, "AVAssetWriter cannot add AAC audio input");
            return nil;
        }
        [_writer addInput:_audioInput];
    }

    if (![_writer startWriting]) {
        didactum_write_nserror(errBuf, errBufLen, "AVAssetWriter startWriting failed", _writer.error);
        return nil;
    }
    [_writer startSessionAtSourceTime:kCMTimeZero];
    _started = YES;
    return self;
}

- (void)dealloc {
    [self cancelIfNeeded];
    if (_audioFormatDesc != NULL) {
        CFRelease(_audioFormatDesc);
        _audioFormatDesc = NULL;
    }
}

- (BOOL)waitUntilInputReady:(AVAssetWriterInput *)input
                     errBuf:(char *)errBuf
                  errBufLen:(size_t)errBufLen {
    for (int i = 0; i < kDidactumReadyMaxWaitIters; i++) {
        if (_writer.status == AVAssetWriterStatusFailed ||
            _writer.status == AVAssetWriterStatusCancelled) {
            didactum_write_nserror(errBuf, errBufLen, "AVAssetWriter failed while waiting", _writer.error);
            return NO;
        }
        if (input.isReadyForMoreMediaData) {
            return YES;
        }
        usleep(1000);
    }
    didactum_write_err(errBuf, errBufLen, "timed out waiting for AVAssetWriterInput readiness");
    return NO;
}

- (int32_t)appendRgbaFrame:(const uint8_t *)rgba
                    length:(size_t)len
                    errBuf:(char *)errBuf
                 errBufLen:(size_t)errBufLen {
    if (_finished || !_started) {
        didactum_write_err(errBuf, errBufLen, "exporter is not active");
        return -1;
    }
    size_t expectedLen = (size_t)_width * (size_t)_height * 4;
    if (rgba == NULL || len < expectedLen) {
        didactum_write_err(errBuf, errBufLen, "invalid RGBA pixel buffer or length");
        return -2;
    }

    if (![self waitUntilInputReady:_videoInput errBuf:errBuf errBufLen:errBufLen]) {
        return -3;
    }

    CVPixelBufferPoolRef pool = _pixelAdaptor.pixelBufferPool;
    if (pool == NULL) {
        didactum_write_err(errBuf, errBufLen, "AVAssetWriter pixelBufferPool is NULL");
        return -4;
    }

    CVPixelBufferRef pb = NULL;
    CVReturn cvRes = CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &pb);
    if (cvRes != kCVReturnSuccess || pb == NULL) {
        didactum_write_err(errBuf, errBufLen, "CVPixelBufferPoolCreatePixelBuffer failed");
        return -5;
    }

    CVPixelBufferLockBaseAddress(pb, 0);
    uint8_t *dstBase = (uint8_t *)CVPixelBufferGetBaseAddress(pb);
    size_t dstStride = CVPixelBufferGetBytesPerRow(pb);
    size_t srcStride = (size_t)_width * 4;

    if (dstBase != NULL && dstStride >= srcStride) {
        for (uint32_t y = 0; y < _height; y++) {
            const uint8_t *srcRow = rgba + (size_t)y * srcStride;
            uint8_t *dstRow = dstBase + (size_t)y * dstStride;
            // Swizzle tightly-packed RGBA8 -> VideoToolbox-native BGRA8.
            for (uint32_t x = 0; x < _width; x++) {
                size_t o = (size_t)x * 4;
                dstRow[o + 0] = srcRow[o + 2]; // B
                dstRow[o + 1] = srcRow[o + 1]; // G
                dstRow[o + 2] = srcRow[o + 0]; // R
                dstRow[o + 3] = srcRow[o + 3]; // A
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(pb, 0);

    CMTime pts = CMTimeMake(_videoFrameIndex, (int32_t)_fps);
    BOOL ok = [_pixelAdaptor appendPixelBuffer:pb withPresentationTime:pts];
    CVPixelBufferRelease(pb);

    if (!ok) {
        didactum_write_nserror(errBuf, errBufLen, "appendPixelBuffer failed", _writer.error);
        return -6;
    }

    _videoFrameIndex += 1;
    return 0;
}

- (int32_t)appendAudioF32:(const float *)pcm
               frameCount:(size_t)frameCount
                   errBuf:(char *)errBuf
                errBufLen:(size_t)errBufLen {
    if (_finished || !_started) {
        didactum_write_err(errBuf, errBufLen, "exporter is not active");
        return -1;
    }
    if (!_hasAudio || _audioInput == nil || _audioFormatDesc == NULL) {
        didactum_write_err(errBuf, errBufLen, "exporter was not configured with an audio track");
        return -2;
    }
    if (frameCount == 0) {
        return 0;
    }
    if (pcm == NULL) {
        didactum_write_err(errBuf, errBufLen, "NULL pcm_f32 buffer with non-zero frameCount");
        return -3;
    }

    size_t bytesPerFrame = sizeof(float) * (size_t)_audioChannels;
    size_t offsetFrames = 0;

    while (offsetFrames < frameCount) {
        size_t chunkFrames = frameCount - offsetFrames;
        if (chunkFrames > kDidactumAudioChunkFrames) {
            chunkFrames = kDidactumAudioChunkFrames;
        }
        size_t byteCount = chunkFrames * bytesPerFrame;

        if (![self waitUntilInputReady:_audioInput errBuf:errBuf errBufLen:errBufLen]) {
            return -4;
        }

        CMBlockBufferRef blockBuf = NULL;
        OSStatus status = CMBlockBufferCreateWithMemoryBlock(
            kCFAllocatorDefault,
            NULL,
            byteCount,
            kCFAllocatorDefault,
            NULL,
            0,
            byteCount,
            kCMBlockBufferAssureMemoryNowFlag,
            &blockBuf
        );
        if (status != kCMBlockBufferNoErr || blockBuf == NULL) {
            didactum_write_err(errBuf, errBufLen, "CMBlockBufferCreateWithMemoryBlock failed");
            return -5;
        }

        const float *chunkPtr = pcm + offsetFrames * (size_t)_audioChannels;
        status = CMBlockBufferReplaceDataBytes(chunkPtr, blockBuf, 0, byteCount);
        if (status != kCMBlockBufferNoErr) {
            CFRelease(blockBuf);
            didactum_write_err(errBuf, errBufLen, "CMBlockBufferReplaceDataBytes failed");
            return -6;
        }

        CMSampleTimingInfo timing;
        timing.duration = CMTimeMake(1, (int32_t)_audioSampleRate);
        timing.presentationTimeStamp = CMTimeMake(_audioFramesWritten, (int32_t)_audioSampleRate);
        timing.decodeTimeStamp = kCMTimeInvalid;

        CMSampleBufferRef sampleBuf = NULL;
        status = CMSampleBufferCreate(
            kCFAllocatorDefault,
            blockBuf,
            true,
            NULL,
            NULL,
            _audioFormatDesc,
            (CMItemCount)chunkFrames,
            1,
            &timing,
            0,
            NULL,
            &sampleBuf
        );
        CFRelease(blockBuf);
        if (status != noErr || sampleBuf == NULL) {
            didactum_write_err(errBuf, errBufLen, "CMSampleBufferCreate failed for audio chunk");
            return -7;
        }

        BOOL appended = [_audioInput appendSampleBuffer:sampleBuf];
        CFRelease(sampleBuf);
        if (!appended) {
            didactum_write_nserror(errBuf, errBufLen, "audio appendSampleBuffer failed", _writer.error);
            return -8;
        }

        _audioFramesWritten += (int64_t)chunkFrames;
        offsetFrames += chunkFrames;
    }

    return 0;
}

- (int32_t)finishWithErrBuf:(char *)errBuf errBufLen:(size_t)errBufLen {
    if (_finished) {
        return 0;
    }
    if (!_started || _writer == nil) {
        didactum_write_err(errBuf, errBufLen, "exporter was never started");
        return -1;
    }

    [_videoInput markAsFinished];
    if (_hasAudio && _audioInput != nil) {
        [_audioInput markAsFinished];
    }

    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    [_writer finishWritingWithCompletionHandler:^{
        dispatch_semaphore_signal(sem);
    }];
    dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);

    _finished = YES;

    if (_writer.status != AVAssetWriterStatusCompleted) {
        didactum_write_nserror(errBuf, errBufLen, "AVAssetWriter finishWriting failed", _writer.error);
        return -2;
    }
    return 0;
}

- (void)cancelIfNeeded {
    if (_started && !_finished && _writer != nil) {
        [_writer cancelWriting];
        _finished = YES;
    }
}

@end

#pragma clang diagnostic pop

// ---------------------------------------------------------------------------
// Public C ABI
// ---------------------------------------------------------------------------

void *didactum_video_export_create(
    const char *output_path_utf8,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    int32_t codec,
    uint32_t video_bitrate,
    uint32_t audio_sample_rate,
    uint32_t audio_channels,
    uint32_t audio_bitrate,
    char *err_buf,
    size_t err_buf_len
) {
    didactum_write_err(err_buf, err_buf_len, "");
    if (output_path_utf8 == NULL || output_path_utf8[0] == '\0') {
        didactum_write_err(err_buf, err_buf_len, "output_path_utf8 is NULL or empty");
        return NULL;
    }

    @autoreleasepool {
        NSString *path = [NSString stringWithUTF8String:output_path_utf8];
        if (path == nil || path.length == 0) {
            didactum_write_err(err_buf, err_buf_len, "output_path_utf8 is not valid UTF-8");
            return NULL;
        }
        DidactumVideoExporterObj *exporter =
            [[DidactumVideoExporterObj alloc] initWithPath:path
                                                     width:width
                                                    height:height
                                                       fps:fps
                                                     codec:codec
                                              videoBitrate:video_bitrate
                                           audioSampleRate:audio_sample_rate
                                             audioChannels:audio_channels
                                              audioBitrate:audio_bitrate
                                                    errBuf:err_buf
                                                 errBufLen:err_buf_len];
        if (exporter == nil) {
            return NULL;
        }
        return (__bridge_retained void *)exporter;
    }
}

int32_t didactum_video_export_append_rgba_frame(
    void *exporter_ptr,
    const uint8_t *rgba_pixels,
    size_t rgba_len,
    char *err_buf,
    size_t err_buf_len
) {
    if (exporter_ptr == NULL) {
        didactum_write_err(err_buf, err_buf_len, "exporter handle is NULL");
        return -1;
    }
    @autoreleasepool {
        DidactumVideoExporterObj *exporter = (__bridge DidactumVideoExporterObj *)exporter_ptr;
        return [exporter appendRgbaFrame:rgba_pixels
                                  length:rgba_len
                                  errBuf:err_buf
                               errBufLen:err_buf_len];
    }
}

int32_t didactum_video_export_append_audio_f32(
    void *exporter_ptr,
    const float *pcm_f32,
    size_t frame_count,
    char *err_buf,
    size_t err_buf_len
) {
    if (exporter_ptr == NULL) {
        didactum_write_err(err_buf, err_buf_len, "exporter handle is NULL");
        return -1;
    }
    @autoreleasepool {
        DidactumVideoExporterObj *exporter = (__bridge DidactumVideoExporterObj *)exporter_ptr;
        return [exporter appendAudioF32:pcm_f32
                             frameCount:frame_count
                                 errBuf:err_buf
                              errBufLen:err_buf_len];
    }
}

int32_t didactum_video_export_finish(
    void *exporter_ptr,
    char *err_buf,
    size_t err_buf_len
) {
    if (exporter_ptr == NULL) {
        didactum_write_err(err_buf, err_buf_len, "exporter handle is NULL");
        return -1;
    }
    @autoreleasepool {
        DidactumVideoExporterObj *exporter = (__bridge DidactumVideoExporterObj *)exporter_ptr;
        return [exporter finishWithErrBuf:err_buf errBufLen:err_buf_len];
    }
}

void didactum_video_export_destroy(void *exporter_ptr) {
    if (exporter_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        DidactumVideoExporterObj *exporter =
            (__bridge_transfer DidactumVideoExporterObj *)exporter_ptr;
        [exporter cancelIfNeeded];
    }
}

int32_t didactum_export_mp4(
    const char *output_path_utf8,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    int32_t codec,
    const uint8_t *rgba_frames,
    uint32_t frame_count,
    const float *pcm_f32,
    size_t pcm_frame_count,
    uint32_t audio_sample_rate,
    uint32_t audio_channels,
    char *err_buf,
    size_t err_buf_len
) {
    if (frame_count == 0 || rgba_frames == NULL) {
        didactum_write_err(err_buf, err_buf_len, "rgba_frames must be non-NULL with frame_count > 0");
        return -1;
    }

    uint32_t effective_sr = (pcm_f32 != NULL && pcm_frame_count > 0) ? audio_sample_rate : 0;
    uint32_t effective_ch = (effective_sr > 0) ? audio_channels : 0;

    void *exporter = didactum_video_export_create(
        output_path_utf8,
        width,
        height,
        fps,
        codec,
        0,
        effective_sr,
        effective_ch,
        0,
        err_buf,
        err_buf_len
    );
    if (exporter == NULL) {
        return -2;
    }

    size_t frame_bytes = (size_t)width * (size_t)height * 4;
    size_t audio_cursor = 0;
    int32_t rc = 0;

    // Interleave video frames and matching audio slices in presentation-time order
    // so AVAssetWriter muxes cleanly with zero backpressure stalls.
    for (uint32_t f = 0; f < frame_count; f++) {
        const uint8_t *frame_ptr = rgba_frames + (size_t)f * frame_bytes;
        rc = didactum_video_export_append_rgba_frame(
            exporter,
            frame_ptr,
            frame_bytes,
            err_buf,
            err_buf_len
        );
        if (rc != 0) {
            didactum_video_export_destroy(exporter);
            return rc;
        }

        if (effective_sr > 0 && audio_cursor < pcm_frame_count) {
            size_t target_audio = (size_t)(((uint64_t)(f + 1) * (uint64_t)effective_sr) / (uint64_t)fps);
            if (target_audio > pcm_frame_count) {
                target_audio = pcm_frame_count;
            }
            if (target_audio > audio_cursor) {
                size_t count = target_audio - audio_cursor;
                rc = didactum_video_export_append_audio_f32(
                    exporter,
                    pcm_f32 + audio_cursor * (size_t)effective_ch,
                    count,
                    err_buf,
                    err_buf_len
                );
                if (rc != 0) {
                    didactum_video_export_destroy(exporter);
                    return rc;
                }
                audio_cursor = target_audio;
            }
        }
    }

    // Flush any remaining trailing audio samples beyond the last video frame boundary.
    if (effective_sr > 0 && audio_cursor < pcm_frame_count) {
        rc = didactum_video_export_append_audio_f32(
            exporter,
            pcm_f32 + audio_cursor * (size_t)effective_ch,
            pcm_frame_count - audio_cursor,
            err_buf,
            err_buf_len
        );
        if (rc != 0) {
            didactum_video_export_destroy(exporter);
            return rc;
        }
    }

    rc = didactum_video_export_finish(exporter, err_buf, err_buf_len);
    didactum_video_export_destroy(exporter);
    return rc;
}
