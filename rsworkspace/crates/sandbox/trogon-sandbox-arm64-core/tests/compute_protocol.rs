use trogon_sandbox_arm64_core::{ComputeProtocol, ComputeReply, Fault, GpuConfig};

fn protocol() -> Result<ComputeProtocol, Fault> {
    ComputeProtocol::new(GpuConfig {
        label: "protocol fixture".into(),
        shared_mib: 16,
        max_buffer: 16 << 20,
        threads: [256, 256, 64],
        local_memory: 16384,
        alignment: 256,
        grid: 65535,
        binary_libraries: true,
    })
}
fn request(operation: u32, client: u32, handle: u64, arg: u64) -> Vec<u8> {
    let mut bytes = 0x4b4d544cu32.to_le_bytes().to_vec();
    bytes.extend(1u32.to_le_bytes());
    bytes.extend(operation.to_le_bytes());
    bytes.extend(client.to_le_bytes());
    bytes.extend(handle.to_le_bytes());
    bytes.extend(arg.to_le_bytes());
    bytes.extend(0u64.to_le_bytes());
    bytes
}
fn status(bytes: &[u8]) -> Result<i32, Fault> {
    Ok(i32::from_le_bytes(bytes[..4].try_into().map_err(|_| Fault::Device)?))
}

#[test]
fn native_protocol_preserves_client_ownership_and_host_failure_atomicity() -> Result<(), Fault> {
    let mut protocol = protocol()?;
    let mut shared = vec![0; 16 << 20];
    let success = |_: &[u8], _: &mut [u8], _: usize| {
        Ok(ComputeReply {
            arg0: 0,
            arg1: 0,
            extra: Vec::new(),
        })
    };
    assert_eq!(
        status(&protocol.execute(&request(2, 7, 0, 0), &mut shared, 32, success)?)?,
        0
    );
    let rejected = protocol.execute(&request(10, 7, 0, 16), &mut shared, 32, |_, _, _| Err(-5))?;
    assert_eq!(status(&rejected)?, -5);
    shared[..16384].fill(0x7f);
    let allocated = protocol.execute(&request(10, 7, 0, 16), &mut shared, 32, success)?;
    assert_eq!(status(&allocated)?, 0);
    assert!(
        shared[..16384].iter().all(|byte| *byte == 0),
        "new buffer reused stale page bytes"
    );
    let handle = u64::from_le_bytes(allocated[8..16].try_into().map_err(|_| Fault::Device)?);
    assert_eq!(&allocated[16..24], &0u64.to_le_bytes());
    assert_eq!(&allocated[24..32], &16384u64.to_le_bytes());
    protocol.execute(&request(2, 9, 0, 0), &mut shared, 32, success)?;
    let mut forwarded = false;
    let refused = protocol.execute(&request(11, 9, handle, 0), &mut shared, 32, |_, _, _| {
        forwarded = true;
        success(&[], &mut [], 0)
    })?;
    assert_eq!(status(&refused)?, -2);
    assert!(!forwarded);
    let freed = protocol.execute(&request(11, 7, handle, 0), &mut shared, 32, success)?;
    assert_eq!(status(&freed)?, 0);
    protocol.reset();
    assert!(!protocol.busy());
    assert!(
        protocol
            .execute(&request(1, 0, 0, 0), &mut shared, 31, success)
            .is_err()
    );
    Ok(())
}
