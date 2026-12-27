# When the transport prepares a method

The mapping from an RPC to a subject depends on both the protobuf descriptor
and the application's routing options. Two transports can use the same
descriptor with different prefixes, so each transport keeps its own mapping.

## Setup and first use

Construction captures the routing settings, encoding choice and metadata
allowlist. A direct client can call methods from different services, so
the transport prepares each method on its first call. It reads the service
and method annotations, checks the subject and stores the subject, URL and
encoding. Later calls reuse that entry. Changing these settings requires a
new transport.

The responder knows all its methods at registration. It prepares the
endpoints and the service's encoding policy then, so incoming requests
need only a content-type check against that policy. A missing request
content type means binary protobuf.

## Per call

A prepared route can be shared by concurrent calls. Each call still needs
its own inbox, deadline, headers and trailers. A unique inbox separates
the replies. Broker permissions control who can subscribe to it.

## Per reply

The inbox and decoder share a single inspection of the reply's protocol
headers. The inbox can close as soon as a terminal reply arrives, even
when the application is still reading earlier items. The transport decodes
each data message as the application consumes it. Only failures need the
error decoder.

[Native RPC reply format](../reference/wire.md)
