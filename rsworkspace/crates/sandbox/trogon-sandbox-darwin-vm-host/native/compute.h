#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

// The aperture is dedicated to a single VM and persists until the device stops.
@interface SandboxCompute : NSObject
@property(nonatomic, readonly) id<MTLDevice> gpu;
@property(nonatomic, readonly) id<MTLBuffer> aperture;
- (instancetype)initWithGPU:(id<MTLDevice>)gpu;
- (NSData *)configuration;
- (NSData *)handleRequest:(NSData *)request writeCapacity:(NSUInteger)capacity;
- (void)reset;
@end
