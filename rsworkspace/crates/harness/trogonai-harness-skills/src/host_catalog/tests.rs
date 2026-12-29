use super::{HostSkill, HostSkillReadError, HostSkillReadRequest, SkillCatalog, SkillError, SkillLimits};

#[test]
fn multibyte_chunk_offsets_advance_safely_and_roundtrip_without_splitting_scalars() {
    // Mix 1-, 2-, 3-, and 4-byte UTF-8 scalars with no newlines so every cut lands on char boundaries.
    let body = "aé中🚀bém🚀中z";
    let limits = SkillLimits {
        max_chunk_bytes: 5,
        ..SkillLimits::default()
    };
    let catalog = SkillCatalog::with_limits([HostSkill::new("unicode", "Multibyte test", body).unwrap()], limits)
        .expect("valid catalog");

    let mut offset = 0usize;
    let mut reassembled = String::new();
    let mut chunks = 0usize;
    while offset < body.len() {
        let read = catalog
            .read(HostSkillReadRequest {
                name: Some("unicode"),
                location: None,
                resource: None,
                offset,
            })
            .expect("chunk read succeeds");
        assert!(read.next_offset > offset, "offset must strictly advance");
        assert!(body.is_char_boundary(read.next_offset));
        reassembled.push_str(&body[offset..read.next_offset]);
        offset = read.next_offset;
        chunks += 1;
        assert!(chunks <= body.len(), "bounded iterations");
    }
    assert_eq!(reassembled, body);
    assert!(chunks > 1);
}

#[test]
fn chunk_budget_smaller_than_leading_multibyte_scalar_returns_limit_exceeded() {
    let catalog = SkillCatalog::with_limits(
        [HostSkill::new("emoji", "Four-byte scalar", "🚀abc").unwrap()],
        SkillLimits {
            max_chunk_bytes: 2,
            ..SkillLimits::default()
        },
    )
    .expect("valid catalog");

    let err = catalog
        .read(HostSkillReadRequest {
            name: Some("emoji"),
            location: None,
            resource: None,
            offset: 0,
        })
        .expect_err("cannot stall when next UTF-8 scalar exceeds chunk budget");
    assert!(matches!(err, HostSkillReadError::LimitExceeded(_)));
}

#[test]
fn mid_character_offset_is_refused_with_invalid_offset() {
    let catalog = SkillCatalog::new([HostSkill::new("utf8", "UTF-8", "🚀ok").unwrap()]).unwrap();
    let err = catalog
        .read(HostSkillReadRequest {
            name: Some("utf8"),
            location: None,
            resource: None,
            offset: 1,
        })
        .expect_err("mid-scalar offset must be refused");
    assert_eq!(err, HostSkillReadError::InvalidOffset);
}

#[test]
fn validation_bounds_and_traversal_refusals_hold() {
    assert_eq!(HostSkill::new("", "d", "b"), Err(SkillError::InvalidName));
    assert_eq!(HostSkill::new("../x", "d", "b"), Err(SkillError::InvalidName));
    let skill = HostSkill::new("safe", "desc", "body").unwrap();
    assert_eq!(
        skill.clone().with_resource("../escape.md", "x"),
        Err(SkillError::InvalidResourcePath)
    );
    let catalog = SkillCatalog::new([skill]).unwrap();
    assert_eq!(
        catalog.read(HostSkillReadRequest {
            name: Some("safe"),
            location: None,
            resource: Some("../escape.md"),
            offset: 0,
        }),
        Err(HostSkillReadError::InvalidResourcePath)
    );
}

#[test]
fn catalog_respects_budgets_even_when_the_omission_notice_does_not_fit() {
    let skill = HostSkill::new("safe", "desc", "body").unwrap();
    for max_catalog_bytes in [1, 200] {
        let catalog = SkillCatalog::with_limits(
            [skill.clone()],
            SkillLimits {
                max_catalog_bytes,
                ..SkillLimits::default()
            },
        )
        .unwrap();
        let section = catalog.prompt_section();
        assert!(section.len() <= max_catalog_bytes);
        if max_catalog_bytes == 1 {
            assert!(section.is_empty());
        } else {
            assert!(section.contains("omitted_count=\"1\""));
            assert!(section.ends_with(" />\n"));
        }
    }
}
