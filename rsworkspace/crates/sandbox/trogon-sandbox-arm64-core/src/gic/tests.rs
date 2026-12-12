use super::*;

const IAR0: u32 = 0xd538c800;
const IAR1: u32 = 0xd538cc00;
const HPPIR1: u32 = 0xd538cc40;
const RPR: u32 = 0xd538cb60;
const EOIR1: u32 = 0xd518cc20;
const PMR: u32 = 0xd5184600;
const CTLR: u32 = 0xd518cc80;
const DIR: u32 = 0xd518cb20;

fn awake() -> Result<Gic, Fault> {
    let mut gic = Gic::default();
    assert_eq!(gic.read_mmio(DISTRIBUTOR + 0xffe8, 4)?, 0x30);
    assert_eq!(gic.read_mmio(REDISTRIBUTOR + 8, 8)?, 16);
    assert_eq!(gic.read_mmio(REDISTRIBUTOR + 0x14, 4)?, 6);
    gic.write_mmio(REDISTRIBUTOR + 0x14, 4, 0)?;
    gic.write_mmio(DISTRIBUTOR, 4, 3)?;
    assert!(gic.write_sys(0xd518ccc0, 1));
    assert!(gic.write_sys(0xd518cce0, 1));
    Ok(gic)
}

#[test]
fn level_spi_survives_split_eoi_and_snapshot_until_device_acknowledges() -> Result<(), Fault> {
    let mut g = awake()?;
    let line = 1 << 4;
    g.write_mmio(DISTRIBUTOR + 0x84, 4, line)?;
    g.write_mmio(DISTRIBUTOR + 0x104, 4, line)?;
    g.write_mmio(DISTRIBUTOR + 0x424, 1, 0x82)?;
    g.set_level(36, true);
    assert!(!g.irq_pending());
    assert_eq!(g.read_sys(HPPIR1), Some(36));
    assert_eq!(g.read_sys(IAR1), Some(1023));
    g.write_sys(PMR, 0xff);
    g.write_sys(CTLR, 2);
    assert!(g.irq_pending());
    assert_eq!(g.read_sys(IAR1), Some(36));
    assert!(!g.irq_pending());
    assert_eq!(g.read_sys(RPR), Some(0x80));
    g.write_sys(EOIR1, 36);
    assert_eq!(g.read_sys(RPR), Some(255));
    assert!(!g.irq_pending());
    let mut fork = Gic::decode(&g.encode())?;
    assert_eq!(g, fork);
    fork.set_level(36, false);
    fork.write_sys(DIR, 36);
    assert!(!fork.irq_pending());
    g.write_sys(DIR, 36);
    assert!(g.irq_pending());
    g.write_mmio(DISTRIBUTOR + 0x184, 4, line)?;
    assert!(!g.irq_pending());
    Ok(())
}

#[test]
fn edge_latches_and_priority_preemption_respect_routing_and_binary_point() -> Result<(), Fault> {
    let mut g = awake()?;
    g.write_sys(PMR, 0xff);
    g.write_mmio(DISTRIBUTOR + 0x84, 4, 0x1e)?;
    g.write_mmio(DISTRIBUTOR + 0x104, 4, 0x1e)?;
    g.write_mmio(DISTRIBUTOR + 0xc08, 4, 0x2a8)?;
    for (id, priority) in [(33, 0x40), (34, 0x48), (35, 0x20)] {
        g.write_mmio(DISTRIBUTOR + 0x400 + id, 1, priority)?;
    }
    g.write_mmio(DISTRIBUTOR + 0x6000 + 33 * 8, 8, 1)?;
    g.set_level(33, true);
    g.set_level(33, false);
    assert!(!g.irq_pending());
    g.write_mmio(DISTRIBUTOR + 0x6000 + 33 * 8, 8, ROUTE_ANY)?;
    assert_eq!(g.read_sys(IAR1), Some(33));
    g.write_sys(0xd518cc60, 3);
    g.set_level(34, true);
    g.set_level(34, false);
    assert_eq!(g.read_sys(IAR1), Some(1023));
    g.set_level(35, true);
    g.set_level(35, false);
    assert_eq!(g.read_sys(IAR1), Some(35));
    assert_eq!(g.read_sys(RPR), Some(0x20));
    g.write_sys(EOIR1, 35);
    assert_eq!(g.read_sys(RPR), Some(0x40));
    g.write_sys(EOIR1, 33);
    assert_eq!(g.read_sys(IAR1), Some(34));
    g.write_sys(EOIR1, 34);
    assert!(!g.irq_pending());
    Ok(())
}

#[test]
fn redistributor_routes_local_sgi_and_level_timer() -> Result<(), Fault> {
    let mut g = awake()?;
    g.write_sys(PMR, 0xff);
    g.write_mmio(SGI_FRAME + 0x100, 4, (1 << 3) | (1 << 27))?;
    g.write_mmio(SGI_FRAME + 0x80, 4, 1 << 27)?;
    g.write_sys(0xd518cbe0, (3 << 24) | (1 << 40));
    assert!(!g.fiq_pending());
    g.write_sys(0xd518cbe0, (3 << 24) | 1);
    assert!(g.fiq_pending());
    assert_eq!(g.read_sys(IAR0), Some(3));
    g.write_sys(0xd518c820, 3);
    g.set_level(27, true);
    assert!(g.irq_pending());
    assert_eq!(g.read_sys(IAR1), Some(27));
    g.set_level(27, false);
    g.write_sys(EOIR1, 27);
    assert!(!g.irq_pending());
    assert!(!g.fiq_pending());
    let mut state = g.encode();
    state[7] |= 1;
    assert!(Gic::decode(&state).is_err());
    assert!(Gic::decode(&state[..18]).is_err());
    Ok(())
}
