#import <AVFoundation/AVFoundation.h>
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <PDFKit/PDFKit.h>
#import <Vision/Vision.h>

#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static NSData *didactum_encode_cgimage_to_rgb_jpeg(CGImageRef image, CGFloat quality) {
    if (image == NULL) {
        return nil;
    }

    size_t width = CGImageGetWidth(image);
    size_t height = CGImageGetHeight(image);
    if (width == 0 || height == 0) {
        return nil;
    }

    CGColorSpaceRef colorSpace = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (colorSpace == NULL) {
        colorSpace = CGColorSpaceCreateDeviceRGB();
    }
    if (colorSpace == NULL) {
        return nil;
    }

    CGBitmapInfo bitmapInfo = (CGBitmapInfo)kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big;
    CGContextRef ctx = CGBitmapContextCreate(
        NULL,
        width,
        height,
        8,
        0,
        colorSpace,
        bitmapInfo
    );
    CGColorSpaceRelease(colorSpace);
    if (ctx == NULL) {
        return nil;
    }

    // Composite onto an opaque white canvas so transparent diagrams remain legible in JPEG.
    CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
    CGContextFillRect(ctx, CGRectMake(0, 0, (CGFloat)width, (CGFloat)height));
    CGContextSetInterpolationQuality(ctx, kCGInterpolationHigh);
    CGContextDrawImage(ctx, CGRectMake(0, 0, (CGFloat)width, (CGFloat)height), image);

    CGImageRef rgbImage = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    if (rgbImage == NULL) {
        return nil;
    }

    NSMutableData *outData = [NSMutableData data];
    CGImageDestinationRef dest = CGImageDestinationCreateWithData(
        (__bridge CFMutableDataRef)outData,
        CFSTR("public.jpeg"),
        1,
        NULL
    );
    if (dest == NULL) {
        CGImageRelease(rgbImage);
        return nil;
    }

    NSDictionary *destProps = @{
        (__bridge NSString *)kCGImageDestinationLossyCompressionQuality: @(quality),
    };
    CGImageDestinationAddImage(dest, rgbImage, (__bridge CFDictionaryRef)destProps);
    BOOL ok = CGImageDestinationFinalize(dest);
    CFRelease(dest);
    CGImageRelease(rgbImage);

    if (!ok || outData.length == 0) {
        return nil;
    }
    return outData;
}

static CGImageRef didactum_rasterize_pdf_page(PDFPage *page, CGFloat dpi, CGFloat maxDim) {
    if (page == nil) {
        return NULL;
    }

    CGRect box = [page boundsForBox:kPDFDisplayBoxMediaBox];
    if (box.size.width <= 0.0 || box.size.height <= 0.0) {
        return NULL;
    }

    NSInteger rot = (([page rotation] % 360) + 360) % 360;
    CGFloat logicalW = (rot == 90 || rot == 270) ? box.size.height : box.size.width;
    CGFloat logicalH = (rot == 90 || rot == 270) ? box.size.width : box.size.height;
    if (logicalW <= 0.0 || logicalH <= 0.0) {
        return NULL;
    }

    CGFloat scale = dpi / 72.0;
    CGFloat longest = logicalW > logicalH ? logicalW : logicalH;
    if (maxDim > 0.0 && longest * scale > maxDim) {
        scale = maxDim / longest;
    }

    size_t pixelW = (size_t)llround(logicalW * scale);
    size_t pixelH = (size_t)llround(logicalH * scale);
    if (pixelW < 1) {
        pixelW = 1;
    }
    if (pixelH < 1) {
        pixelH = 1;
    }

    CGColorSpaceRef colorSpace = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (colorSpace == NULL) {
        colorSpace = CGColorSpaceCreateDeviceRGB();
    }
    if (colorSpace == NULL) {
        return NULL;
    }

    CGBitmapInfo bitmapInfo = (CGBitmapInfo)kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big;
    CGContextRef ctx = CGBitmapContextCreate(
        NULL,
        pixelW,
        pixelH,
        8,
        0,
        colorSpace,
        bitmapInfo
    );
    CGColorSpaceRelease(colorSpace);
    if (ctx == NULL) {
        return NULL;
    }

    CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
    CGContextFillRect(ctx, CGRectMake(0, 0, (CGFloat)pixelW, (CGFloat)pixelH));
    CGContextSaveGState(ctx);
    CGContextScaleCTM(ctx, scale, scale);
    [page drawWithBox:kPDFDisplayBoxMediaBox toContext:ctx];
    CGContextRestoreGState(ctx);

    CGImageRef image = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    return image;
}

/// One entry per recognized line: text, confidence and a bounding box normalized to 0...1 with a
/// top-left origin (Vision reports bottom-left), in reading order.
static NSArray<NSDictionary *> *didactum_run_vision_ocr_lines(CGImageRef cgImage) {
    if (cgImage == NULL) {
        return @[];
    }

    VNRecognizeTextRequest *request = [[VNRecognizeTextRequest alloc] init];
    request.recognitionLevel = VNRequestTextRecognitionLevelAccurate;
    request.usesLanguageCorrection = YES;

    VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCGImage:cgImage options:@{}];
    NSError *error = nil;
    BOOL ok = [handler performRequests:@[request] error:&error];
    if (!ok || error != nil) {
        return @[];
    }

    NSMutableArray<NSDictionary *> *lines = [NSMutableArray array];
    for (VNRecognizedTextObservation *obs in request.results) {
        NSArray<VNRecognizedText *> *candidates = [obs topCandidates:1];
        if (candidates.count == 0 || candidates[0].string.length == 0) {
            continue;
        }
        CGRect box = obs.boundingBox;
        [lines addObject:@{
            @"text": candidates[0].string,
            @"x": @(box.origin.x),
            @"y": @(1.0 - box.origin.y - box.size.height),
            @"width": @(box.size.width),
            @"height": @(box.size.height),
            @"confidence": @(candidates[0].confidence),
        }];
    }

    [lines sortUsingComparator:^NSComparisonResult(NSDictionary *a, NSDictionary *b) {
        double ay = [a[@"y"] doubleValue], by = [b[@"y"] doubleValue];
        double tolerance = MIN([a[@"height"] doubleValue], [b[@"height"] doubleValue]) * 0.5;
        if (fabs(ay - by) > tolerance) {
            return ay < by ? NSOrderedAscending : NSOrderedDescending;
        }
        return [a[@"x"] doubleValue] <= [b[@"x"] doubleValue] ? NSOrderedAscending : NSOrderedDescending;
    }];
    return lines;
}

static NSString *didactum_lines_text(NSArray<NSDictionary *> *lines) {
    NSMutableArray<NSString *> *texts = [NSMutableArray arrayWithCapacity:lines.count];
    for (NSDictionary *line in lines) {
        [texts addObject:line[@"text"]];
    }
    return [texts componentsJoinedByString:@"\n"];
}

static NSString *didactum_run_vision_ocr(CGImageRef cgImage) {
    if (cgImage == NULL) {
        return @"";
    }

    VNRecognizeTextRequest *request = [[VNRecognizeTextRequest alloc] init];
    request.recognitionLevel = VNRequestTextRecognitionLevelAccurate;
    request.usesLanguageCorrection = YES;

    VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCGImage:cgImage options:@{}];
    NSError *error = nil;
    BOOL ok = [handler performRequests:@[request] error:&error];
    if (!ok || error != nil) {
        return @"";
    }

    NSMutableArray<NSString *> *lines = [NSMutableArray array];
    for (VNRecognizedTextObservation *obs in request.results) {
        NSArray<VNRecognizedText *> *candidates = [obs topCandidates:1];
        if (candidates.count > 0 && candidates[0].string.length > 0) {
            [lines addObject:candidates[0].string];
        }
    }
    return [lines componentsJoinedByString:@"\n"];
}

int32_t didactum_normalize_image_to_jpeg(
    const uint8_t *data,
    size_t len,
    uint32_t max_dim,
    uint8_t **out_ptr,
    size_t *out_len
) {
    if (data == NULL || len == 0 || out_ptr == NULL || out_len == NULL) {
        return -1;
    }
    *out_ptr = NULL;
    *out_len = 0;

    @autoreleasepool {
        NSData *inputData = [NSData dataWithBytesNoCopy:(void *)data length:len freeWhenDone:NO];
        if (inputData == nil) {
            return -1;
        }

        CGImageSourceRef source = CGImageSourceCreateWithData((__bridge CFDataRef)inputData, NULL);
        if (source == NULL || CGImageSourceGetCount(source) == 0) {
            if (source != NULL) {
                CFRelease(source);
            }
            return -2;
        }

        uint32_t targetMax = (max_dim == 0) ? 2048U : max_dim;
        NSDictionary *props = CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(source, 0, NULL));
        if (props != nil) {
            NSNumber *wNum = props[(__bridge NSString *)kCGImagePropertyPixelWidth];
            NSNumber *hNum = props[(__bridge NSString *)kCGImagePropertyPixelHeight];
            uint32_t origMax = 0;
            if (wNum != nil && hNum != nil) {
                uint32_t w = [wNum unsignedIntValue];
                uint32_t h = [hNum unsignedIntValue];
                origMax = (w > h) ? w : h;
            }
            if (origMax > 0 && origMax < targetMax) {
                targetMax = origMax;
            }
        }

        NSDictionary *thumbOpts = @{
            (__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
            (__bridge NSString *)kCGImageSourceCreateThumbnailWithTransform: @YES,
            (__bridge NSString *)kCGImageSourceShouldCacheImmediately: @YES,
            (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize: @(targetMax),
        };

        CGImageRef thumb = CGImageSourceCreateThumbnailAtIndex(
            source,
            0,
            (__bridge CFDictionaryRef)thumbOpts
        );
        CFRelease(source);
        if (thumb == NULL) {
            return -3;
        }

        NSData *jpegData = didactum_encode_cgimage_to_rgb_jpeg(thumb, 0.86);
        CGImageRelease(thumb);
        if (jpegData == nil || jpegData.length == 0) {
            return -4;
        }

        uint8_t *buf = (uint8_t *)malloc(jpegData.length);
        if (buf == NULL) {
            return -5;
        }
        memcpy(buf, jpegData.bytes, jpegData.length);
        *out_ptr = buf;
        *out_len = jpegData.length;
        return 0;
    }
}

// One page as an RGB JPEG (150 dpi, 2048 px cap), for the on-screen document viewer.
int32_t didactum_render_pdf_page(
    const uint8_t *data,
    size_t len,
    uint32_t page_index,
    uint8_t **out_ptr,
    size_t *out_len
) {
    if (data == NULL || len == 0 || out_ptr == NULL || out_len == NULL) {
        return -1;
    }
    *out_ptr = NULL;
    *out_len = 0;

    @autoreleasepool {
        PDFDocument *doc = [[PDFDocument alloc] initWithData:[NSData dataWithBytes:data length:len]];
        if (doc == nil || (NSUInteger)page_index >= [doc pageCount]) {
            return -2;
        }
        CGImageRef image = didactum_rasterize_pdf_page([doc pageAtIndex:page_index], 150.0, 2048.0);
        if (image == NULL) {
            return -3;
        }
        NSData *jpeg = didactum_encode_cgimage_to_rgb_jpeg(image, 0.82);
        CGImageRelease(image);
        if (jpeg == nil || jpeg.length == 0) {
            return -4;
        }
        uint8_t *buf = (uint8_t *)malloc(jpeg.length);
        if (buf == NULL) {
            return -5;
        }
        memcpy(buf, jpeg.bytes, jpeg.length);
        *out_ptr = buf;
        *out_len = jpeg.length;
        return 0;
    }
}

int32_t didactum_extract_pdf(
    const uint8_t *data,
    size_t len,
    uint32_t max_pages,
    uint32_t max_ocr_pages,
    char **out_json_utf8
) {
    if (data == NULL || len == 0 || out_json_utf8 == NULL) {
        return -1;
    }
    *out_json_utf8 = NULL;

    @autoreleasepool {
        NSData *pdfData = [NSData dataWithBytes:data length:len];
        if (pdfData == nil) {
            return -1;
        }

        PDFDocument *doc = [[PDFDocument alloc] initWithData:pdfData];
        if (doc == nil) {
            return -2;
        }

        NSUInteger pageCount = [doc pageCount];
        NSUInteger limitPages = (max_pages == 0 || (NSUInteger)max_pages > pageCount)
            ? pageCount
            : (NSUInteger)max_pages;

        NSMutableArray<NSString *> *pageChunks = [NSMutableArray arrayWithCapacity:limitPages];
        NSMutableArray<NSString *> *renderedPagesB64 = [NSMutableArray array];
        NSUInteger ocrUsed = 0;
        NSCharacterSet *ws = [NSCharacterSet whitespaceAndNewlineCharacterSet];

        NSMutableArray<NSDictionary *> *pages = [NSMutableArray arrayWithCapacity:limitPages];

        for (NSUInteger i = 0; i < limitPages; i++) {
            @autoreleasepool {
                PDFPage *page = [doc pageAtIndex:i];
                if (page == nil) {
                    continue;
                }

                NSString *rawText = [page string];
                NSString *trimmed = (rawText != nil) ? [rawText stringByTrimmingCharactersInSet:ws] : @"";
                NSString *pageText = trimmed;
                NSArray<NSDictionary *> *lines = @[];
                BOOL usedOcr = NO;

                if (trimmed.length < 40 && ocrUsed < (NSUInteger)max_ocr_pages) {
                    CGImageRef cgImage = didactum_rasterize_pdf_page(page, 150.0, 2048.0);
                    if (cgImage != NULL) {
                        NSArray<NSDictionary *> *found = didactum_run_vision_ocr_lines(cgImage);
                        NSString *ocrText = [didactum_lines_text(found) stringByTrimmingCharactersInSet:ws];
                        if (ocrText.length > pageText.length) {
                            pageText = ocrText;
                            lines = found;
                            usedOcr = YES;
                        }

                        NSData *jpegData = didactum_encode_cgimage_to_rgb_jpeg(cgImage, 0.82);
                        CGImageRelease(cgImage);

                        if (jpegData != nil && jpegData.length > 0) {
                            NSString *b64 = [jpegData base64EncodedStringWithOptions:0];
                            if (b64 != nil && b64.length > 0) {
                                [renderedPagesB64 addObject:b64];
                            }
                        }
                        ocrUsed += 1;
                    }
                }

                if (pageText.length > 0) {
                    if (limitPages > 1) {
                        [pageChunks addObject:[NSString stringWithFormat:@"--- Page %lu ---\n%@", (unsigned long)(i + 1), pageText]];
                    } else {
                        [pageChunks addObject:pageText];
                    }
                }
                [pages addObject:@{
                    @"page": @(i + 1),
                    @"text": pageText ?: @"",
                    @"ocr": @(usedOcr),
                    @"lines": lines,
                }];
            }
        }

        NSString *combinedText = [pageChunks componentsJoinedByString:@"\n\n"];
        NSDictionary *payload = @{
            @"pageCount": @(pageCount),
            @"text": combinedText ?: @"",
            @"renderedPagesB64": renderedPagesB64,
            @"pages": pages,
        };

        NSError *jsonError = nil;
        NSData *jsonData = [NSJSONSerialization dataWithJSONObject:payload options:0 error:&jsonError];
        if (jsonData == nil || jsonError != nil) {
            return -3;
        }

        char *buf = (char *)malloc(jsonData.length + 1);
        if (buf == NULL) {
            return -4;
        }
        memcpy(buf, jsonData.bytes, jsonData.length);
        buf[jsonData.length] = '\0';
        *out_json_utf8 = buf;
        return 0;
    }
}

/// Vision OCR of a photo (HEIC/JPEG/PNG...), EXIF-oriented, as NUL-terminated UTF-8 lines.
int32_t didactum_ocr_image(const uint8_t *data, size_t len, char **out_utf8) {
    if (data == NULL || len == 0 || out_utf8 == NULL) {
        return -1;
    }
    *out_utf8 = NULL;

    @autoreleasepool {
        NSData *inputData = [NSData dataWithBytes:data length:len];
        CGImageSourceRef source = CGImageSourceCreateWithData((__bridge CFDataRef)inputData, NULL);
        if (source == NULL || CGImageSourceGetCount(source) == 0) {
            if (source != NULL) {
                CFRelease(source);
            }
            return -2;
        }
        NSDictionary *thumbOpts = @{
            (__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
            (__bridge NSString *)kCGImageSourceCreateThumbnailWithTransform: @YES,
            (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize: @(4096),
        };
        CGImageRef image = CGImageSourceCreateThumbnailAtIndex(source, 0, (__bridge CFDictionaryRef)thumbOpts);
        CFRelease(source);
        if (image == NULL) {
            return -3;
        }
        NSString *text = didactum_run_vision_ocr(image);
        CGImageRelease(image);

        const char *utf8 = [text UTF8String];
        size_t textLen = (utf8 != NULL) ? strlen(utf8) : 0;
        char *buf = (char *)malloc(textLen + 1);
        if (buf == NULL) {
            return -4;
        }
        if (textLen > 0) {
            memcpy(buf, utf8, textLen);
        }
        buf[textLen] = '\0';
        *out_utf8 = buf;
        return 0;
    }
}

/// Vision OCR of a photo as a JSON array of line boxes (see `didactum_run_vision_ocr_lines`).
int32_t didactum_ocr_image_lines(const uint8_t *data, size_t len, char **out_json_utf8) {
    if (data == NULL || len == 0 || out_json_utf8 == NULL) {
        return -1;
    }
    *out_json_utf8 = NULL;

    @autoreleasepool {
        NSData *inputData = [NSData dataWithBytes:data length:len];
        CGImageSourceRef source = CGImageSourceCreateWithData((__bridge CFDataRef)inputData, NULL);
        if (source == NULL || CGImageSourceGetCount(source) == 0) {
            if (source != NULL) {
                CFRelease(source);
            }
            return -2;
        }
        NSDictionary *thumbOpts = @{
            (__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
            (__bridge NSString *)kCGImageSourceCreateThumbnailWithTransform: @YES,
            (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize: @(4096),
        };
        CGImageRef image = CGImageSourceCreateThumbnailAtIndex(source, 0, (__bridge CFDictionaryRef)thumbOpts);
        CFRelease(source);
        if (image == NULL) {
            return -3;
        }
        NSArray<NSDictionary *> *lines = didactum_run_vision_ocr_lines(image);
        CGImageRelease(image);

        NSData *jsonData = [NSJSONSerialization dataWithJSONObject:lines options:0 error:nil];
        if (jsonData == nil) {
            return -5;
        }
        char *buf = (char *)malloc(jsonData.length + 1);
        if (buf == NULL) {
            return -4;
        }
        memcpy(buf, jsonData.bytes, jsonData.length);
        buf[jsonData.length] = '\0';
        *out_json_utf8 = buf;
        return 0;
    }
}

static AVSpeechSynthesizer *didactum_synth(void) {
    static AVSpeechSynthesizer *synth = nil;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        synth = [[AVSpeechSynthesizer alloc] init];
    });
    return synth;
}

/// Number of installed system voices for a BCP-47 language prefix (NULL or "" counts all).
int32_t didactum_voice_count(const char *lang_utf8) {
    @autoreleasepool {
        NSString *prefix = (lang_utf8 != NULL) ? [NSString stringWithUTF8String:lang_utf8] : @"";
        int32_t count = 0;
        for (AVSpeechSynthesisVoice *voice in [AVSpeechSynthesisVoice speechVoices]) {
            if (prefix.length == 0 || [voice.language hasPrefix:prefix]) {
                count += 1;
            }
        }
        return count;
    }
}

/// Speak `text_utf8` with the best installed voice for `lang_utf8` (BCP-47, may be NULL), replacing
/// anything already speaking. Returns 0 when speech started.
int32_t didactum_speak(const char *text_utf8, const char *lang_utf8, float rate) {
    if (text_utf8 == NULL) {
        return -1;
    }
    @autoreleasepool {
        NSString *text = [NSString stringWithUTF8String:text_utf8];
        if (text == nil || [text stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]].length == 0) {
            return -1;
        }
        AVSpeechUtterance *utterance = [AVSpeechUtterance speechUtteranceWithString:text];
        NSString *lang = (lang_utf8 != NULL) ? [NSString stringWithUTF8String:lang_utf8] : @"";
        if (lang.length > 0) {
            AVSpeechSynthesisVoice *voice = [AVSpeechSynthesisVoice voiceWithLanguage:lang];
            if (voice == nil) {
                return -2;
            }
            utterance.voice = voice;
        }
        if (rate > 0.0f) {
            utterance.rate = MIN(MAX(rate, AVSpeechUtteranceMinimumSpeechRate), AVSpeechUtteranceMaximumSpeechRate);
        }
        AVSpeechSynthesizer *synth = didactum_synth();
        if (synth.speaking) {
            [synth stopSpeakingAtBoundary:AVSpeechBoundaryImmediate];
        }
        [synth speakUtterance:utterance];
        return 0;
    }
}

void didactum_speak_stop(void) {
    @autoreleasepool {
        [didactum_synth() stopSpeakingAtBoundary:AVSpeechBoundaryImmediate];
    }
}

/// Hardware-accelerated 16x16 grayscale luma grid via ImageIO DCT thumbnail scaling (<0.5ms).
int32_t didactum_frame_luma_grid(
    const uint8_t *data,
    size_t len,
    uint8_t out_16x16[256]
) {
    if (data == NULL || len == 0 || out_16x16 == NULL) {
        return -1;
    }

    @autoreleasepool {
        NSData *inputData = [NSData dataWithBytesNoCopy:(void *)data length:len freeWhenDone:NO];
        if (inputData == nil) {
            return -1;
        }

        CGImageSourceRef source = CGImageSourceCreateWithData((__bridge CFDataRef)inputData, NULL);
        if (source == NULL || CGImageSourceGetCount(source) == 0) {
            if (source != NULL) {
                CFRelease(source);
            }
            return -2;
        }

        NSDictionary *thumbOpts = @{
            (__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
            (__bridge NSString *)kCGImageSourceCreateThumbnailWithTransform: @YES,
            (__bridge NSString *)kCGImageSourceShouldCacheImmediately: @YES,
            (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize: @(16),
        };

        CGImageRef thumb = CGImageSourceCreateThumbnailAtIndex(
            source,
            0,
            (__bridge CFDictionaryRef)thumbOpts
        );
        CFRelease(source);
        if (thumb == NULL) {
            return -3;
        }

        CGColorSpaceRef graySpace = CGColorSpaceCreateWithName(kCGColorSpaceGenericGrayGamma2_2);
        if (graySpace == NULL) {
            graySpace = CGColorSpaceCreateDeviceGray();
        }
        if (graySpace == NULL) {
            CGImageRelease(thumb);
            return -4;
        }

        CGContextRef ctx = CGBitmapContextCreate(
            out_16x16,
            16,
            16,
            8,
            16,
            graySpace,
            (CGBitmapInfo)kCGImageAlphaNone
        );
        CGColorSpaceRelease(graySpace);
        if (ctx == NULL) {
            CGImageRelease(thumb);
            return -5;
        }

        // Composite onto opaque white so transparent diagrams map deterministically to luma.
        CGContextSetGrayFillColor(ctx, 1.0, 1.0);
        CGContextFillRect(ctx, CGRectMake(0, 0, 16.0, 16.0));
        CGContextSetInterpolationQuality(ctx, kCGInterpolationMedium);
        CGContextDrawImage(ctx, CGRectMake(0, 0, 16.0, 16.0), thumb);

        CGContextRelease(ctx);
        CGImageRelease(thumb);
        return 0;
    }
}

void didactum_free_buf(void *ptr) {
    if (ptr != NULL) {
        free(ptr);
    }
}

/// TCC-safe probe for macOS on-device speech recognition availability.
///
/// Never invokes `SFSpeechRecognizer` unless the running process is a bundled app with
/// `CFBundleIdentifier`, `NSSpeechRecognitionUsageDescription`, and
/// `NSMicrophoneUsageDescription` all present and non-empty in its `Info.plist`,
/// so CLI / `cargo test` binaries never crash under macOS TCC.
int32_t didactum_speech_available(void) {
    @autoreleasepool {
        NSBundle *bundle = [NSBundle mainBundle];
        NSDictionary *info = [bundle infoDictionary];
        if (info == nil) {
            return 0;
        }
        id bundleId = info[@"CFBundleIdentifier"];
        id speechDesc = info[@"NSSpeechRecognitionUsageDescription"];
        id micDesc = info[@"NSMicrophoneUsageDescription"];
        if (![bundleId isKindOfClass:[NSString class]] || [(NSString *)bundleId length] == 0) {
            return 0;
        }
        if (![speechDesc isKindOfClass:[NSString class]] || [(NSString *)speechDesc length] == 0) {
            return 0;
        }
        if (![micDesc isKindOfClass:[NSString class]] || [(NSString *)micDesc length] == 0) {
            return 0;
        }
        Class recognizerClass = NSClassFromString(@"SFSpeechRecognizer");
        if (recognizerClass == Nil) {
            return 0;
        }
        return 1;
    }
}
