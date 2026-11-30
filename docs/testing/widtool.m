// widtool.c — print window ids for an app, and capture one by id.
// Build: clang -framework Foundation -framework CoreGraphics -o widtool widtool.c
#include <Foundation/Foundation.h>
#include <CoreGraphics/CoreGraphics.h>
#include <stdio.h>

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc < 2) {
            fprintf(stderr, "usage: widtool <owner-substring> [min-height]\n");
            return 64;
        }
        NSString *needle = [NSString stringWithUTF8String:argv[1]];
        double minHeight = argc > 2 ? atof(argv[2]) : 0;

        NSArray *list = CFBridgingRelease(
            CGWindowListCopyWindowInfo(kCGWindowListOptionAll, kCGNullWindowID));
        for (NSDictionary *w in list) {
            NSString *owner = w[(id)kCGWindowOwnerName] ?: @"";
            if ([owner rangeOfString:needle options:NSCaseInsensitiveSearch].location == NSNotFound) continue;
            CGRect b;
            CGRectMakeWithDictionaryRepresentation(
                (__bridge CFDictionaryRef)w[(id)kCGWindowBounds], &b);
            if (b.size.height < minHeight) continue;
            printf("%d %.0f %.0f %.0f %.0f %s\n",
                   [w[(id)kCGWindowNumber] intValue],
                   b.origin.x, b.origin.y, b.size.width, b.size.height,
                   w[(id)kCGWindowIsOnscreen] ? "onscreen" : "offscreen");
        }
    }
    return 0;
}
