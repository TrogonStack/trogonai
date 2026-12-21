use super::{Transition, Transitions};
use crate::vx::VxError;
use crate::vx::tests::fake as fake_vx;

#[tokio::test]
async fn wake_fences_duplicate_and_stale_dormancy_operations_per_machine() -> anyhow::Result<()> {
    let (directory, api) = fake_vx(
        r#"
test "$1 $4 $5" = "machine --wait --json"
echo "$2 $3" >> "$0.calls"
case "$2" in
    hibernate) target=hibernated ;;
    wake) target=running ;;
    *) exit 2 ;;
esac
printf '{"machine":"%s","phase":"%s"}\n' "$3" "$target"
"#,
    )?;
    let transitions = Transitions::default();
    for op in [
        Transition::Hibernate(1),
        Transition::Hibernate(1),
        Transition::Wake(1),
        Transition::Hibernate(1),
        Transition::Hibernate(2),
        Transition::Wake(1),
    ] {
        transitions.apply(&api, "mch_a", op).await?;
    }
    transitions.apply(&api, "mch_b", Transition::Hibernate(1)).await?;
    let calls = std::fs::read_to_string(directory.path().join("vx.calls"))?;
    assert_eq!(calls, "hibernate mch_a\nwake mch_a\nhibernate mch_a\nhibernate mch_b\n");
    Ok(())
}

#[tokio::test]
async fn repeated_pause_requires_matching_current_and_wanted_phase() -> anyhow::Result<()> {
    let (_directory, api) = fake_vx(
        r#"
case "$*" in
    'machine pause mch_a --wait --json'|'machine resume mch_a --wait --json') exit 4 ;;
    'machine get mch_a --json') echo '{"id":"mch_a","phase":"paused","wanted":"paused"}' ;;
    *) exit 2 ;;
esac
"#,
    )?;
    Transition::Pause.run(&api, "mch_a").await?;
    assert!(matches!(
        Transition::Resume.run(&api, "mch_a").await,
        Err(VxError::Failed(4))
    ));
    Ok(())
}

#[tokio::test]
async fn wrong_machine_or_unsettled_phase_never_confirms_a_transition() -> anyhow::Result<()> {
    let (_directory, api) = fake_vx(r#"echo '{"machine":"mch_b","phase":"running"}'"#)?;
    assert!(matches!(
        Transition::Resume.run(&api, "mch_a").await,
        Err(VxError::Unconfirmed)
    ));
    assert!(matches!(
        Transition::Pause.run(&api, "mch_b").await,
        Err(VxError::Unconfirmed)
    ));
    Transition::Resume.run(&api, "mch_b").await?;
    Ok(())
}
