use super::*;

#[test]
fn dashboard_requires_explicit_deployment_opt_in_even_with_oidc_or_local_token_entry() {
    let console =
        DashboardFeatures::from_toml("kind = 'DashboardFeatures'\n[spec]\nenabled = ['provider-settings']").unwrap();
    for vars in [env(&SIGN_IN_VARS), env(&[(BROWSER_TOKEN_ENTRY, LOCAL_DEVELOPMENT)])] {
        for disabled in [&DashboardFeatures::default(), &console] {
            assert_eq!(
                BrowserAccess::deployment(&vars, disabled).unwrap(),
                BrowserAccess::WithoutSignIn(TokenEntry::Off)
            );
        }
        assert_eq!(
            BrowserAccess::deployment(&vars, &features()).unwrap(),
            BrowserAccess::from_env(&vars).unwrap()
        );
    }
}

#[tokio::test]
async fn dashboard_pages_assets_and_sign_in_routes_are_mounted_only_together() {
    let http = reqwest::Client::new();
    for enabled in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let settings = if enabled {
            features()
        } else {
            DashboardFeatures::default()
        };
        let routes = BrowserRoutes::SignIn(SignInReadiness::pending(PublicUrl::parse(&origin).unwrap()));
        let app = routes.mount(Router::new(), Some(public_authentication(&origin)), &settings);
        tokio::spawn(async move { axum::serve(listener, app).await });
        for path in [
            "/board?enabled=board",
            "/board/inspect?board=brd-1",
            "/board.js",
            "/board.css",
            "/board/inspect.css",
            "/board/inspect.js",
            "/board/inspect-terminal.js",
            "/board/inspect-emojis.js",
            "/session.js",
            "/projects.js",
            "/dashboard.js",
            WELL_KNOWN_AUTHENTICATION_PATH,
            AUTHENTICATION_CONFIG_PATH,
        ] {
            for method in [reqwest::Method::GET, reqwest::Method::HEAD] {
                let response = http.request(method, format!("{origin}{path}")).send().await.unwrap();
                if enabled {
                    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store", "{path}");
                }
                assert_eq!(
                    response.status(),
                    if enabled { StatusCode::OK } else { StatusCode::NOT_FOUND },
                    "{path}"
                );
            }
        }
        let write = http
            .post(format!("{origin}/board/markdown"))
            .body("**Board**")
            .send()
            .await
            .unwrap();
        assert_eq!(
            write.status(),
            if enabled { StatusCode::OK } else { StatusCode::NOT_FOUND }
        );
        if !enabled {
            for path in ["/auth/login", "/auth/session", "/auth/callback", CAPABILITIES_PATH] {
                let response = http.get(format!("{origin}{path}")).send().await.unwrap();
                assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            }
            let logout = http.post(format!("{origin}/auth/logout")).send().await.unwrap();
            assert_eq!(logout.status(), StatusCode::NOT_FOUND);
        }
    }
}
