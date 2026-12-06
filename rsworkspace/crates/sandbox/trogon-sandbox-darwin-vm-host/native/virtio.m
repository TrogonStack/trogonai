#import "compute.h"
#import <Virtualization/Virtualization.h>

#if defined(__MAC_27_0)
API_AVAILABLE(macos(27.0))
@interface ComputeDeviceDelegate
    : NSObject <VZCustomVirtioDeviceConfigurationDelegate,
                VZCustomVirtioDeviceDelegate>
@property(strong) SandboxCompute *compute;
@property BOOL mapped;
@property BOOL stopping;
@end

@implementation ComputeDeviceDelegate
- (void)customVirtioConfiguration:(VZCustomVirtioDeviceConfiguration *)config
                  didCreateDevice:(VZCustomVirtioDevice *)device {
  device.delegate = self;
}

- (void)customVirtioDeviceDidAcceptDriverOk:(VZCustomVirtioDevice *)device {
  if (self.mapped)
    return;
  VZVirtioSharedMemoryRegion *region = device.sharedMemoryRegions.firstObject;
  if (!region || region.size != self.compute.aperture.length) {
    [device requestDeviceReset];
    return;
  }
  [region mapMemory:self.compute.aperture.contents
               atOffset:0
                   size:region.size
      completionHandler:^(NSError *error) {
        if (self.stopping)
          return;
        if (error) {
          [device requestDeviceReset];
          return;
        }
        self.mapped = YES;
        VZVirtioQueue *queue = [device queueAtIndex:0];
        if (queue)
          [self customVirtioDevice:device didReceiveNotificationForQueue:queue];
      }];
}

- (void)customVirtioDevice:(VZCustomVirtioDevice *)device
    didReceiveNotificationForQueue:(VZVirtioQueue *)queue {
  if (!self.mapped || self.stopping)
    return;
  // Yield the serial device queue regularly so a stopped VM cannot starve
  // lifecycle notifications.
  for (int i = 0; i < 64; i++) {
    VZVirtioQueueElement *element = [queue nextElement];
    if (!element)
      return;
    @autoreleasepool {
      NSUInteger input = element.readBuffersAvailableByteCount,
                 output = element.writeBuffersAvailableByteCount;
      NSError *error = nil;
      if (input < 40 || input > 8 * 1024 * 1024 + 40 || output < 32) {
        [element returnToQueue];
        [device requestDeviceReset];
        return;
      }
      NSData *request = [element readBytesWithExactLength:input error:&error];
      if (!request) {
        [element returnToQueue];
        [device requestDeviceReset];
        return;
      }
      NSData *response;
      @try {
        response = [self.compute handleRequest:request writeCapacity:output];
      } @catch (NSException *exception) {
        // No host object or diagnostic string crosses the device boundary.
        [element returnToQueue];
        [device requestDeviceReset];
        return;
      }
      BOOL ok = response.length <= output && [element writeData:response
                                                          error:&error];
      [element returnToQueue];
      if (!ok) {
        [device requestDeviceReset];
        return;
      }
    }
  }
  dispatch_async(device.deviceQueue, ^{
    [self customVirtioDevice:device didReceiveNotificationForQueue:queue];
  });
}

- (void)customVirtioDeviceWillReset:(VZCustomVirtioDevice *)device {
  [self.compute reset];
}

- (void)customVirtioDeviceWillStop:(VZCustomVirtioDevice *)device {
  self.stopping = YES;
  [self.compute reset];
}
@end
#endif

// Returns a retained delegate. The caller keeps it alive until after the VM is
// stopped.
void *sandbox_configure_compute(VZVirtualMachineConfiguration *config) {
#if defined(__MAC_27_0)
  if (@available(macOS 27.0, *)) {
    id<MTLDevice> gpu = MTLCreateSystemDefaultDevice();
    SandboxCompute *compute = [[SandboxCompute alloc] initWithGPU:gpu];
    if (!compute)
      return NULL;
    ComputeDeviceDelegate *delegate = [ComputeDeviceDelegate new];
    delegate.compute = compute;
    VZCustomVirtioDeviceConfiguration *device =
        [VZCustomVirtioDeviceConfiguration new];
    device.deviceID = 0x50;
    device.PCIClassID = 3;
    device.PCISubclassID = 2;
    device.virtioQueueCount = 1;
    device.supportsSaveRestore = NO;
    device.deviceSpecificConfiguration =
        [[VZVirtioDeviceSpecificConfiguration alloc]
            initWithConfigurationData:compute.configuration];
    device.sharedMemoryRegions =
        @[ [[VZVirtioSharedMemoryRegionConfiguration alloc]
            initWithRegionID:0
                        size:compute.aperture.length] ];
    dispatch_queue_t queue =
        dispatch_queue_create("sandbox.native.compute", DISPATCH_QUEUE_SERIAL);
    device.provider = [[VZCustomVirtioDeviceDelegateProvider alloc]
        initWithDeviceQueue:queue
                   delegate:delegate];
    config.customVirtioDevices = @[ device ];
    return (__bridge_retained void *)delegate;
  }
#endif
  return NULL;
}
