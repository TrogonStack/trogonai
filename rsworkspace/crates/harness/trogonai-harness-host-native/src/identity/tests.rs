use super::*;

#[test]
fn a_machine_with_users_names_the_one_running_trogonai() {
    let name = profile_user();
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        let name = name.expect("a machine with users");
        assert!(name.starts_with("uid-"), "{name}");
        assert!(name["uid-".len()..].parse::<u32>().is_ok(), "{name}");
    } else {
        assert_eq!(name, None);
    }
}
