import {
  method,
  service,
  MethodOptionsSchema as EndpointSchema,
  ServiceOptionsSchema as DiscoverySchema,
  SubjectLayout,
} from '@buf/trogonstack_trogon-proto.bufbuild_es/trogon/nats/micro/v1alpha1/options_pb.js';
import { create, createFileRegistry, setExtension } from '@bufbuild/protobuf';
import {
  FileDescriptorProtoSchema,
  MethodOptionsSchema,
  ServiceOptionsSchema,
  file_google_protobuf_wrappers,
} from '@bufbuild/protobuf/wkt';

// Exercise the serialized custom options as a generated service descriptor would.
export function fixture({
  name = 'EchoService',
  pkg = 'example.echo.v1',
  layouts = [SubjectLayout.PACKAGE_METHOD],
  subjects = ['echo.say'],
  contentType,
  annotated = true,
  streamingInput = false,
  includeJoinAndChat = false,
} = {}) {
  const discovery = create(ServiceOptionsSchema);
  const endpoint = create(MethodOptionsSchema);
  if (annotated) {
    setExtension(
      discovery,
      service,
      create(DiscoverySchema, {
        subjectLayouts: layouts,
        contentType,
        version: '1.2.3',
        description: 'Echo test service',
        metadata: { team: 'echo' },
      }),
    );
    setExtension(
      endpoint,
      method,
      create(EndpointSchema, { endpointSubjects: subjects, metadata: { operation: 'say' } }),
    );
  }
  const message = {
    inputType: '.google.protobuf.StringValue',
    outputType: '.google.protobuf.StringValue',
    clientStreaming: streamingInput,
  };
  const file = create(FileDescriptorProtoSchema, {
    name: 'echo.proto',
    package: pkg,
    syntax: 'proto3',
    dependency: ['google/protobuf/wrappers.proto'],
    service: [
      {
        name,
        options: discovery,
        method: [
          { ...message, name: 'Say', options: endpoint },
          { ...message, name: 'Watch', serverStreaming: true },
          ...(includeJoinAndChat
            ? [
                { ...message, name: 'Join', clientStreaming: true },
                { ...message, name: 'Chat', clientStreaming: true, serverStreaming: true },
              ]
            : []),
        ],
      },
    ],
  });
  return createFileRegistry(file, () => file_google_protobuf_wrappers).getService(pkg ? `${pkg}.${name}` : name);
}

export const echo = fixture();

export function trackOptionReads(descriptor) {
  const reads = [];
  for (const { name, proto } of [descriptor, ...descriptor.methods]) {
    const { options } = proto;
    Object.defineProperty(proto, 'options', {
      configurable: true,
      get() {
        reads.push(name);
        return options;
      },
    });
  }
  return reads;
}
