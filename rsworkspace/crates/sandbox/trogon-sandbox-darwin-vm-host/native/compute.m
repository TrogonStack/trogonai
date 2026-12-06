#import "compute.h"
#import <unistd.h>

// Layouts are interpreted as little-endian fields; guest bytes need not be
// aligned.
static uint64_t load64(const uint8_t *p) {
  uint64_t v;
  memcpy(&v, p, sizeof(v));
  return CFSwapInt64LittleToHost(v);
}
static uint32_t load32(const uint8_t *p) {
  uint32_t v;
  memcpy(&v, p, sizeof(v));
  return CFSwapInt32LittleToHost(v);
}
static uint16_t load16(const uint8_t *p) {
  uint16_t v;
  memcpy(&v, p, sizeof(v));
  return CFSwapInt16LittleToHost(v);
}
static void put64(uint8_t *p, uint64_t v) {
  v = CFSwapInt64HostToLittle(v);
  memcpy(p, &v, sizeof(v));
}
static void put32(uint8_t *p, uint32_t v) {
  v = CFSwapInt32HostToLittle(v);
  memcpy(p, &v, sizeof(v));
}

static const uint32_t protocolMagic = 0x4b4d544c;
static const NSUInteger budget = 32 * 1024 * 1024;
static const NSUInteger page = 16384;

typedef NS_ENUM(uint32_t, Operation) {
  DeviceInfo = 1,
  OpenClient = 2,
  CloseClient = 3,
  AllocateBuffer = 10,
  ReleaseBuffer = 11,
  CompileSource = 20,
  LoadLibrary = 21,
  ReleaseLibrary = 22,
  FindFunction = 23,
  ReleaseFunction = 24,
  MakePipeline = 25,
  ReleasePipeline = 26,
  MakeQueue = 30,
  ReleaseQueue = 31,
  Submit = 40,
  WaitQueue = 41
};
typedef NS_ENUM(uint8_t, ResourceKind) {
  Buffer,
  Library,
  Function,
  Pipeline,
  Queue
};

@interface ComputeResource : NSObject
@property ResourceKind kind;
@property(strong) id object;
@property NSRange range;
@property uint64_t sequence;
@property uint64_t startTime;
@property uint64_t endTime;
@end
@implementation ComputeResource
@end

typedef NSMutableDictionary<NSNumber *, ComputeResource *> ResourceTable;

static NSData *reply(int status, uint64_t handle, uint64_t first,
                     uint64_t second, NSData *extra) {
  NSMutableData *result = [NSMutableData dataWithLength:32];
  uint8_t *p = result.mutableBytes;
  put32(p, (uint32_t)status);
  put32(p + 4, (uint32_t)extra.length);
  put64(p + 8, handle);
  put64(p + 16, first);
  put64(p + 24, second);
  if (extra)
    [result appendData:extra];
  return result;
}

static NSData *failure(int status) { return reply(status, 0, 0, 0, nil); }

static BOOL volumeFits(uint64_t x, uint64_t y, uint64_t z, uint64_t limit) {
  return x && y && z && x <= limit / y && x * y <= limit / z;
}

@implementation SandboxCompute {
  NSMutableDictionary<NSNumber *, ResourceTable *> *_clients;
  NSMutableIndexSet *_pages;
  uint32_t _nextHandle;
  NSUInteger _resourceCount;
  NSUInteger _libraryInputBytes;
  BOOL _timedOut;
}

- (instancetype)initWithGPU:(id<MTLDevice>)gpu {
  if (!(self = [super init]))
    return nil;
  if (!gpu.hasUnifiedMemory || getpagesize() != page)
    return nil;
  _gpu = gpu;
  _aperture = [gpu newBufferWithLength:budget
                               options:MTLResourceStorageModeShared];
  if (!_aperture || (uintptr_t)_aperture.contents % page)
    return nil;
  _pages = [NSMutableIndexSet indexSet];
  _clients = [NSMutableDictionary dictionary];
  return self;
}

- (void)reset {
  [_clients removeAllObjects];
  [_pages removeAllIndexes];
  _resourceCount = 0;
  if (!_timedOut)
    memset(_aperture.contents, 0, budget);
}

- (NSData *)configuration {
  NSMutableData *bytes = [NSMutableData dataWithLength:80];
  uint8_t *p = bytes.mutableBytes;
  put32(p, protocolMagic);
  put32(p + 4, 1);
  put32(p + 8, (uint32_t)page);
  put32(p + 12,
        3); // Unified shared memory and native compiled Metal libraries.
  put64(p + 16, budget);
  put64(p + 24, budget);
  put64(p + 32, budget);
  MTLSize size = _gpu.maxThreadsPerThreadgroup;
  put32(p + 40, (uint32_t)size.width);
  put32(p + 44, (uint32_t)size.height);
  put32(p + 48, (uint32_t)size.depth);
  put32(p + 52, (uint32_t)_gpu.maxThreadgroupMemoryLength);
  put64(p + 56, _gpu.registryID);
  put64(p + 64, 1);
  put32(p + 72, 1);
  put32(p + 76, 1);
  return bytes;
}

- (NSData *)info {
  NSMutableData *bytes = [NSMutableData dataWithLength:256];
  uint8_t *p = bytes.mutableBytes;
  snprintf((char *)p, 128, "%s", _gpu.name.UTF8String);
  put64(p + 128, _gpu.registryID);
  put64(p + 136, budget);
  put64(p + 144, budget);
  put64(p + 152, budget);
  uint64_t families = 0;
  for (int i = 0; i < 10; i++)
    if ([_gpu supportsFamily:(MTLGPUFamily)(MTLGPUFamilyApple1 + i)])
      families |= UINT64_C(1) << i;
  if ([_gpu supportsFamily:MTLGPUFamilyMetal3])
    families |= UINT64_C(1) << 24;
  put64(p + 160, families);
  MTLSize size = _gpu.maxThreadsPerThreadgroup;
  put32(p + 168, (uint32_t)size.width);
  put32(p + 172, (uint32_t)size.height);
  put32(p + 176, (uint32_t)size.depth);
  put32(p + 180, (uint32_t)_gpu.maxThreadgroupMemoryLength);
  put32(p + 184, (uint32_t)page);
  put32(p + 188, 3);
  return bytes;
}

- (void)freeResource:(ComputeResource *)resource {
  _resourceCount--;
  if (resource.kind == Buffer) {
    NSRange bytes = resource.range;
    memset((uint8_t *)_aperture.contents + bytes.location, 0, bytes.length);
    [_pages removeIndexesInRange:NSMakeRange(bytes.location / page,
                                             bytes.length / page)];
  }
}

- (NSData *)allocate:(uint64_t)length
             options:(uint64_t)options
             inTable:(ResourceTable *)table {
  if (!length || length > budget ||
      ((options >> 4) & 15) != MTLStorageModeShared)
    return failure(-22);
  NSUInteger count = (length + page - 1) / page;
  for (NSUInteger i = 0; i <= budget / page - count;) {
    NSRange region = NSMakeRange(i, count);
    NSUInteger occupied = [_pages indexGreaterThanOrEqualToIndex:i];
    if (occupied != NSNotFound && occupied < NSMaxRange(region)) {
      i = occupied + 1;
      continue;
    }
    [_pages addIndexesInRange:region];
    ComputeResource *buffer = [ComputeResource new];
    buffer.kind = Buffer;
    buffer.range = NSMakeRange(i * page, count * page);
    uint32_t token = ++_nextHandle;
    _resourceCount++;
    table[@(token)] = buffer;
    return reply(0, token, buffer.range.location, buffer.range.length, nil);
  }
  return failure(-28);
}

- (int)encode:(NSData *)commands
        table:(ResourceTable *)resources
         into:(id<MTLCommandBuffer>)submission {
  const uint8_t *p = commands.bytes;
  NSUInteger remaining = commands.length, count = 0;
  uint64_t remainingThreads = UINT64_C(1) << 24;
  id<MTLComputeCommandEncoder> encoder = nil;
  id<MTLComputePipelineState> pipeline = nil;
  @try {
    while (remaining) {
      if (remaining < 8 || ++count > 4096)
        return -22;
      uint16_t op = load16(p);
      uint32_t size = load32(p + 4);
      if (size < 8 || size > remaining || (size & 7))
        return -22;
      if (op != 1 && !encoder)
        return -22;
      switch (op) {
      case 1:
        if (encoder || size != 8 || load16(p + 2) != 0)
          return -22;
        encoder = [submission computeCommandEncoder];
        pipeline = nil;
        if (!encoder)
          return -101;
        break;
      case 2:
        if (size != 8)
          return -22;
        [encoder endEncoding];
        encoder = nil;
        pipeline = nil;
        break;
      case 3: {
        if (size != 16)
          return -22;
        ComputeResource *entry = resources[@(load64(p + 8))];
        if (!entry || entry.kind != Pipeline)
          return -2;
        pipeline = entry.object;
        [encoder setComputePipelineState:pipeline];
        break;
      }
      case 4: {
        if (size != 32 || load32(p + 8) >= 31)
          return -22;
        uint64_t handle = load64(p + 16), offset = load64(p + 24);
        if (!handle && !offset) {
          [encoder setBuffer:nil offset:0 atIndex:load32(p + 8)];
          break;
        }
        ComputeResource *entry = resources[@(handle)];
        if (!entry || entry.kind != Buffer || offset >= entry.range.length)
          return -22;
        [encoder setBuffer:_aperture
                    offset:entry.range.location + offset
                   atIndex:load32(p + 8)];
        break;
      }
      case 6: {
        if (size < 16 || load32(p + 8) >= 31)
          return -22;
        uint32_t length = load32(p + 12);
        if (!length || length > 4096 || length > size - 16)
          return -22;
        [encoder setBytes:p + 16 length:length atIndex:load32(p + 8)];
        break;
      }
      case 8:
      case 9: {
        if (size != 56 || !pipeline)
          return -22;
        MTLSize grid =
            MTLSizeMake(load64(p + 8), load64(p + 16), load64(p + 24));
        MTLSize group =
            MTLSizeMake(load64(p + 32), load64(p + 40), load64(p + 48));
        MTLSize max = _gpu.maxThreadsPerThreadgroup;
        if (group.width > max.width || group.height > max.height ||
            group.depth > max.depth ||
            !volumeFits(group.width, group.height, group.depth,
                        pipeline.maxTotalThreadsPerThreadgroup))
          return -22;
        uint64_t threadsPerGridElement =
            op == 8 ? group.width * group.height * group.depth : 1;
        if (!volumeFits(grid.width, grid.height, grid.depth,
                        remainingThreads / threadsPerGridElement))
          return -22;
        remainingThreads -=
            grid.width * grid.height * grid.depth * threadsPerGridElement;
        if (op == 8)
          [encoder dispatchThreadgroups:grid threadsPerThreadgroup:group];
        else
          [encoder dispatchThreads:grid threadsPerThreadgroup:group];
        break;
      }
      default:
        return -95;
      }
      p += size;
      remaining -= size;
    }
    return (count && !encoder) ? 0 : -22;
  } @finally {
    if (encoder)
      [encoder endEncoding];
  }
}

- (NSData *)handleRequest:(NSData *)request writeCapacity:(NSUInteger)capacity {
  if (_timedOut)
    return failure(-110);
  if (capacity < 32 || request.length < 40 ||
      request.length > 8 * 1024 * 1024 + 40)
    return failure(-22);
  const uint8_t *p = request.bytes;
  if (load32(p) != protocolMagic || load32(p + 4) != 1)
    return failure(-22);
  uint32_t op = load32(p + 8), client = load32(p + 12);
  uint64_t handle = load64(p + 16), a = load64(p + 24), b = load64(p + 32);
  const uint8_t *input = p + 40;
  NSUInteger size = request.length - 40;
  if (op == DeviceInfo)
    return capacity >= 288 ? reply(0, 0, 0, 0, [self info]) : failure(-28);
  ResourceTable *table = _clients[@(client)];
  if (op == OpenClient) {
    if (table || _clients.count >= 32)
      return failure(-28);
    _clients[@(client)] = [NSMutableDictionary dictionary];
    return reply(0, 0, 0, 0, nil);
  }
  if (!table)
    return failure(-1);
  if (op == CloseClient) {
    for (ComputeResource *entry in table.allValues)
      [self freeResource:entry];
    [_clients removeObjectForKey:@(client)];
    return reply(0, 0, 0, 0, nil);
  }
  ComputeResource *entry = table[@(handle)];
  if (op == ReleaseBuffer || op == ReleaseLibrary || op == ReleaseFunction ||
      op == ReleasePipeline || op == ReleaseQueue) {
    ResourceKind expected = op == ReleaseBuffer     ? Buffer
                            : op == ReleaseLibrary  ? Library
                            : op == ReleaseFunction ? Function
                            : op == ReleasePipeline ? Pipeline
                                                    : Queue;
    if (!entry || entry.kind != expected)
      return failure(-2);
    [self freeResource:entry];
    [table removeObjectForKey:@(handle)];
    return reply(0, 0, 0, 0, nil);
  }
  if (op == Submit || op == WaitQueue) {
    if (!entry || entry.kind != Queue)
      return failure(-2);
    if (op == WaitQueue)
      return (a && a <= entry.sequence)
                 ? reply(0, 0, entry.startTime, entry.endTime, nil)
                 : failure(-22);
    if (!size || size > 1024 * 1024 || entry.sequence == UINT64_MAX)
      return failure(-22);
    id<MTLCommandBuffer> submission =
        [(id<MTLCommandQueue>)entry.object commandBuffer];
    if (!submission)
      return failure(-101);
    int status = [self encode:[request subdataWithRange:NSMakeRange(40, size)]
                        table:table
                         into:submission];
    if (status)
      return failure(status);
    dispatch_semaphore_t completion = dispatch_semaphore_create(0);
    [submission addCompletedHandler:^(id<MTLCommandBuffer> finished) {
      (void)finished;
      dispatch_semaphore_signal(completion);
    }];
    [submission commit];
    if (dispatch_semaphore_wait(
            completion, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC))) {
      // GPU work that has already started cannot be cancelled. Retire this
      // lease's device without reusing memory the command may still access.
      _timedOut = YES;
      return failure(-110);
    }
    if (submission.status != MTLCommandBufferStatusCompleted)
      return failure(-101);
    entry.startTime = (uint64_t)(submission.GPUStartTime * 1e9);
    entry.endTime = (uint64_t)(submission.GPUEndTime * 1e9);
    entry.sequence++;
    return reply(0, 0, entry.sequence, 0, nil);
  }
  if (_resourceCount >= 512 || _nextHandle == UINT32_MAX)
    return failure(-28);
  if (op == AllocateBuffer)
    return [self allocate:a options:b inTable:table];
  // Drivers may retain compiled code after the guest releases a library handle.
  // Charge library input to the lease for its entire lifetime.
  if (op == CompileSource || op == LoadLibrary) {
    if (size > budget - _libraryInputBytes)
      return failure(-28);
    _libraryInputBytes += size;
  }
  ComputeResource *created = [ComputeResource new];
  uint64_t first = 0, second = 0;
  switch (op) {
  case LoadLibrary: {
    if (!size)
      return failure(-22);
    dispatch_data_t blob = dispatch_data_create(
        input, size, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
          (void)request.length;
        });
    created.kind = Library;
    created.object = [_gpu newLibraryWithData:blob error:nil];
    break;
  }
  case CompileSource: {
    if (size < 24 || load32(input + 12) != 0 || load32(input + 8) != size - 24)
      return failure(-95);
    NSString *source = [[NSString alloc] initWithBytes:input + 24
                                                length:size - 24
                                              encoding:NSUTF8StringEncoding];
    if (!source)
      return failure(-22);
    created.kind = Library;
    created.object = [_gpu newLibraryWithSource:source options:nil error:nil];
    break;
  }
  case FindFunction: {
    if (!entry || entry.kind != Library)
      return failure(-2);
    if (size < 16 || load32(input + 4) != 0 || !load32(input) ||
        load32(input) > size - 16)
      return failure(-95);
    NSString *name = [[NSString alloc] initWithBytes:input + 16
                                              length:load32(input)
                                            encoding:NSUTF8StringEncoding];
    if (!name)
      return failure(-22);
    created.kind = Function;
    created.object = [(id<MTLLibrary>)entry.object newFunctionWithName:name];
    break;
  }
  case MakePipeline: {
    if (!entry || entry.kind != Function)
      return failure(-2);
    id<MTLComputePipelineState> pipeline =
        [_gpu newComputePipelineStateWithFunction:entry.object error:nil];
    created.kind = Pipeline;
    created.object = pipeline;
    first = (uint64_t)pipeline.maxTotalThreadsPerThreadgroup |
            ((uint64_t)pipeline.threadExecutionWidth << 32);
    second = pipeline.staticThreadgroupMemoryLength;
    break;
  }
  case MakeQueue:
    created.kind = Queue;
    created.object = [_gpu newCommandQueueWithMaxCommandBufferCount:1];
    break;
  default:
    return failure(-95);
  }
  if (!created.object)
    return failure(-100);
  uint32_t token = ++_nextHandle;
  _resourceCount++;
  table[@(token)] = created;
  return reply(0, token, first, second, nil);
}
@end
