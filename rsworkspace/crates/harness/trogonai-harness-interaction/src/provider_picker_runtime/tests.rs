use super::*;
use trogonai_harness_input::Editor;
use trogonai_harness_types::config::CredentialSource;

struct TestAuth {
    source: Option<CredentialSource>,
    mask_count: usize,
    save_in_flight: bool,
    inventory_refresh_active: bool,
    available: SourceSet,
}

impl ProviderPickerAuth for TestAuth {
    fn source_inventory_refresh_active(&self) -> bool {
        self.inventory_refresh_active
    }

    fn credential_source(&self) -> Option<CredentialSource> {
        self.source
    }

    fn available_sources(&self) -> SourceSet {
        self.available
    }

    fn api_key_mask_count(&self) -> usize {
        self.mask_count
    }

    fn api_key_inline_active(&self) -> bool {
        true
    }

    fn api_key_save_in_flight(&self) -> bool {
        self.save_in_flight
    }

    fn loaded_team_selection(&self) -> Option<&TeamSelection> {
        None
    }
}

struct TestSelection {
    provider: ProviderId,
}

impl ProviderPickerSelection for TestSelection {
    fn active_provider(&self) -> ProviderId {
        self.provider
    }
}

struct TestEffects;

impl ProviderPickerEffects for TestEffects {
    type Error = std::convert::Infallible;

    fn refresh_source_inventory(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn load_teams_for_provider_picker(&mut self) -> Result<TeamColumnLoad, Self::Error> {
        Ok(TeamColumnLoad::Ready)
    }

    fn begin_sign_in_for_provider_picker(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn apply_source_choice(&mut self, _: CredentialSource) -> Result<bool, Self::Error> {
        Ok(true)
    }

    fn apply_provider_choice(&mut self, _: ProviderId) -> Result<(), Self::Error> {
        Ok(())
    }

    fn apply_team_choice(&mut self, _: usize) -> Result<bool, Self::Error> {
        Ok(true)
    }

    fn open_api_key_picker_inline(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn release_loaded_team_selection(&mut self) {}

    fn cancel_inline_api_key_entry(&mut self) {}

    fn clear_composer(&mut self) {}

    fn replace_composer(&mut self, editor: &mut Editor, text: &str) -> Result<(), Self::Error> {
        editor.rewrite(&trogonai_harness_host::Tracer::disabled(), text);
        Ok(())
    }

    fn request_footer_render(&mut self) {}
}

fn column_for(auth: &TestAuth, selection: &TestSelection, editor: &Editor) -> ColumnBuffer {
    let mut column = ColumnBuffer::new();
    let query = editor
        .pickers()
        .active_provider_picker_query(editor.composer())
        .expect("provider picker query");
    let _ = column_options(auth, selection, editor.composer(), query, &mut column);
    column
}

#[test]
fn exact_label_matching_ignores_case_and_surrounding_spaces() {
    let mut column = ColumnBuffer::new();
    column.push_row("vercel", "");
    column.push_row("codex", "");

    assert_eq!(exact_label(" CODEX ", &column).as_deref(), Some("codex"));
    assert_eq!(exact_label("cod", &column), None);
    assert_eq!(exact_label("", &column), None);
}

#[test]
fn model_provider_identity_stays_aligned_with_the_catalog_slugs() {
    let mut slugs = [""; provider_picker_catalog::MAX_PROVIDER_OPTIONS];
    let count = provider_picker_catalog::provider_options(&mut slugs);
    for slug in &slugs[..count] {
        let id = parse_provider_slug(slug).expect("catalog slug parses");
        assert_eq!(
            *slug,
            ProviderEntry::of(id).map(|entry| entry.slug).unwrap_or(id.label())
        );
    }
}

#[test]
fn provider_column_lists_every_provider_and_marks_the_active_one() {
    let auth = TestAuth {
        source: Some(CredentialSource::AiGatewayApiKey),
        mask_count: 0,
        save_in_flight: false,
        inventory_refresh_active: false,
        available: SourceSet::empty(),
    };
    let selection = TestSelection {
        provider: ProviderId::Gateway,
    };
    let mut editor = Editor::default();
    editor.rewrite(&trogonai_harness_host::Tracer::disabled(), "/provider ");
    let column = column_for(&auth, &selection, &editor);
    assert!(column.count() >= 2);
    assert_eq!(column.label(0), Some("vercel"));
    assert_eq!(column.annotation(0), Some("current"));
    for index in 1..column.count() {
        assert_eq!(column.annotation(index), Some(""));
    }
}

#[test]
fn provider_column_requires_matching_authentication_for_a_current_annotation() {
    let selection = TestSelection {
        provider: ProviderId::Gateway,
    };
    let mut editor = Editor::default();
    editor.rewrite(&trogonai_harness_host::Tracer::disabled(), "/provider ");
    for source in [None, Some(CredentialSource::ChatgptSubscription)] {
        let auth = TestAuth {
            source,
            mask_count: 0,
            save_in_flight: false,
            inventory_refresh_active: false,
            available: SourceSet::empty(),
        };
        let column = column_for(&auth, &selection, &editor);
        for index in 0..column.count() {
            assert_eq!(column.annotation(index), Some(""));
        }
    }
    let auth = TestAuth {
        source: Some(CredentialSource::HostManaged),
        mask_count: 0,
        save_in_flight: false,
        inventory_refresh_active: false,
        available: SourceSet::empty(),
    };
    assert_eq!(column_for(&auth, &selection, &editor).annotation(0), Some("current"));
}

#[test]
fn provider_column_narrows_to_what_was_typed() {
    let auth = TestAuth {
        source: None,
        mask_count: 0,
        save_in_flight: false,
        inventory_refresh_active: false,
        available: SourceSet::empty(),
    };
    let selection = TestSelection {
        provider: ProviderId::Gateway,
    };
    let mut editor = Editor::default();
    editor.rewrite(&trogonai_harness_host::Tracer::disabled(), "/provider gro");
    let column = column_for(&auth, &selection, &editor);
    assert_eq!(column.count(), 1);
    assert_eq!(column.label(0), Some("grok"));
}

#[test]
fn provider_picker_loading_preserves_query_and_selection() {
    let mut auth = TestAuth {
        source: None,
        mask_count: 0,
        save_in_flight: false,
        inventory_refresh_active: true,
        available: SourceSet::empty(),
    };
    let selection = TestSelection {
        provider: ProviderId::Gateway,
    };
    let mut editor = Editor::default();
    editor.rewrite(&trogonai_harness_host::Tracer::disabled(), "/provider co");
    editor
        .pickers_mut()
        .provider_highlight_mut(ProviderPickerStage::Provider)
        .expect("provider highlight")
        .select(2);

    let pending = column_for(&auth, &selection, &editor);
    assert_eq!(pending.count(), 1);
    assert_eq!(pending.label(0), Some("checking credentials..."));
    let _ = autocomplete(&auth, &selection, &mut editor, &mut TestEffects);
    navigate(&auth, &selection, &mut editor, MenuStep::Next);
    assert_eq!(editor.composer().text(), "/provider co");
    assert_eq!(
        editor
            .pickers()
            .provider_highlight(ProviderPickerStage::Provider)
            .expect("provider highlight")
            .row(),
        2
    );

    auth.inventory_refresh_active = false;
    let ready = column_for(&auth, &selection, &editor);
    assert_eq!(ready.count(), 1);
    assert_eq!(ready.label(0), Some("codex"));
    let _ = autocomplete(&auth, &selection, &mut editor, &mut TestEffects);
    assert_eq!(editor.composer().text(), "/provider codex");
}

#[test]
fn method_column_marks_the_credential_the_active_provider_is_using() {
    let auth = TestAuth {
        source: Some(CredentialSource::AiGatewayApiKey),
        mask_count: 0,
        save_in_flight: false,
        inventory_refresh_active: false,
        available: SourceSet::empty(),
    };
    let selection = TestSelection {
        provider: ProviderId::Gateway,
    };
    let mut editor = Editor::default();
    editor.rewrite(&trogonai_harness_host::Tracer::disabled(), "/provider vercel ");
    editor
        .pickers_mut()
        .begin_provider_picker_flow("vercel", "", ProviderPickerStage::Method);
    let column = column_for(&auth, &selection, &editor);
    assert_eq!(column.count(), 2);
    assert_eq!(column.label(0), Some("oauth"));
    assert_eq!(column.annotation(0), Some(""));
    assert_eq!(column.label(1), Some("api-key"));
    assert_eq!(column.annotation(1), Some("current"));
}

#[test]
fn subscription_provider_has_no_method_column_to_open() {
    let auth = TestAuth {
        source: None,
        mask_count: 0,
        save_in_flight: false,
        inventory_refresh_active: false,
        available: SourceSet::empty(),
    };
    let selection = TestSelection {
        provider: ProviderId::Gateway,
    };
    let mut editor = Editor::default();
    editor.rewrite(&trogonai_harness_host::Tracer::disabled(), "/provider codex ");
    editor
        .pickers_mut()
        .begin_provider_picker_flow("codex", "", ProviderPickerStage::Method);
    assert_eq!(column_for(&auth, &selection, &editor).count(), 0);
}

#[test]
fn key_column_is_a_masked_field_not_a_list_of_options() {
    let auth = TestAuth {
        source: None,
        mask_count: 0,
        save_in_flight: false,
        inventory_refresh_active: false,
        available: SourceSet::empty(),
    };
    let selection = TestSelection {
        provider: ProviderId::Gateway,
    };
    let mut editor = Editor::default();
    editor.rewrite(&trogonai_harness_host::Tracer::disabled(), "/provider vercel api-key ");
    editor
        .pickers_mut()
        .begin_provider_picker_flow("vercel", "api-key", ProviderPickerStage::ApiKey);

    let empty = column_for(&auth, &selection, &editor);
    assert_eq!(empty.count(), 1);
    assert!(
        empty
            .label(0)
            .expect("label")
            .ends_with(provider_picker_catalog::KEY_FIELD_PLACEHOLDER)
    );

    let mut auth = auth;
    auth.mask_count = 4;
    let typed = column_for(&auth, &selection, &editor);
    assert_eq!(typed.count(), 1);
    assert!(
        !typed
            .label(0)
            .expect("label")
            .contains(provider_picker_catalog::KEY_FIELD_PLACEHOLDER)
    );

    auth.save_in_flight = true;
    let saving = column_for(&auth, &selection, &editor);
    assert_eq!(saving.count(), 1);
    assert_eq!(saving.label(0), Some("saving the key..."));
}

#[test]
fn key_source_column_offers_only_detected_keys_plus_new() {
    let auth = TestAuth {
        source: None,
        mask_count: 0,
        save_in_flight: false,
        inventory_refresh_active: false,
        available: SourceSet::empty(),
    };
    let selection = TestSelection {
        provider: ProviderId::Gateway,
    };
    let mut editor = Editor::default();
    editor.rewrite(&trogonai_harness_host::Tracer::disabled(), "/provider vercel api-key ");
    editor
        .pickers_mut()
        .begin_provider_picker_flow("vercel", "api-key", ProviderPickerStage::KeySource);

    let bare = column_for(&auth, &selection, &editor);
    assert_eq!(bare.count(), 1);
    assert_eq!(bare.label(0), Some("new"));

    let auth = TestAuth {
        source: Some(CredentialSource::AiGatewayApiKey),
        mask_count: 0,
        save_in_flight: false,
        inventory_refresh_active: false,
        available: SourceSet::empty()
            .with(CredentialSource::AiGatewayApiKey)
            .with(CredentialSource::StoredKey),
    };
    let full = column_for(&auth, &selection, &editor);
    assert_eq!(full.count(), 3);
    assert_eq!(full.label(0), Some("env"));
    assert!(full.annotation(0).expect("annotation").contains("current"));
    assert_eq!(full.label(1), Some("saved"));
    assert!(!full.annotation(1).expect("annotation").contains("current"));
}
