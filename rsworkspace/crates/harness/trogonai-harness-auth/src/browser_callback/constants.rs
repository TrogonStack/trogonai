/// The largest request a browser redirect may arrive as.
pub(super) const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// The runtime logo, inline so the page needs no image request under its CSP.
pub(super) const CALLBACK_LOGO: &str = concat!(
    r##"<svg class="brand" width="64" height="64" viewBox="0 0 180 180" fill="none" "##,
    r##"xmlns="http://www.w3.org/2000/svg" role="img" aria-label="trogonai">"##,
    r##"<rect width="180" height="180" rx="37" fill="#000"/>"##,
    r##"<g transform="translate(34 33.95) scale(0.7186) translate(-166.241 0)"><path fill="#fff" d=""##,
    r##"M237.892 0C243.178 0 249.383 1.419 253.025 3.074L255.093 4.014L250.076 18.63L247.677 17.746"##,
    r##"C244.901 16.723 241.938 15.8 238.491 15.8C234.984 15.8 232.787 16.56 231.08 18.321"##,
    r##"C229.231 20.23 227.629 23.64 226.229 29.758L225.136 34.851H241.669L260.432 34.95L260.694 34.951"##,
    r##"L260.842 35.169L278.854 61.633L296.736 34.95H320.866L291.676 76.74L322.102 119.75H299.331"##,
    r##"L299.182 119.546L241.144 40.478L239.35 49.4H222.069L205.688 127.208C203.927 135.709 201.185 142.838 196.777 147.866"##,
    r##"C192.27 153.008 186.201 155.75 178.342 155.75C174.181 155.75 170.746 155.109 167.909 154.107L166.241 153.519V137.182"##,
    r##"L166.899 137.4L169.531 138.278C172.182 139.162 174.414 139.8 177.142 139.8C178.528 139.8 179.703 139.526 180.732 138.98"##,
    r##"C181.764 138.434 182.677 137.6 183.52 136.442C185.304 133.989 186.716 130.135 187.897 124.672L203.76 49.4H189.874"##,
    r##"L191.759 39.438L192.039 39.346L206.818 34.467L208.154 28.642C210.516 18.207 213.772 10.938 218.708 6.318"##,
    r##"C223.737 1.612 230.127 0 237.892 0ZM273.987 99.084L260.073 120.25H234.541L261.003 82.022L273.987 99.084Z"##,
    r##""/></g></svg>"##
);

pub(super) const CALLBACK_PAGE_START: &str = concat!(
    r##"<!doctype html><html lang="en"><head><meta charset="utf-8">"##,
    r##"<meta name="viewport" content="width=device-width,initial-scale=1">"##,
    r##"<title>trogonai</title><style>"##,
    r##":root{color-scheme:light dark;font-family:"Geist Mono",ui-monospace,SFMono-Regular,Menlo,monospace;"##,
    r##"--background:#fff;--foreground:#171717;--muted:#666;--border:#e5e5e5}"##,
    r##"@media(prefers-color-scheme:dark){:root{--background:#0a0a0a;--foreground:#ededed;--muted:#a1a1a1;--border:#333}}"##,
    r##"*{box-sizing:border-box}"##,
    r##"body{margin:0;min-height:100vh;min-height:100svh;padding:32px 24px;display:grid;place-items:center;"##,
    r##"background:var(--background);color:var(--foreground);-webkit-font-smoothing:antialiased}"##,
    r##"main{width:100%;max-width:400px;text-align:center}"##,
    r##".brand{display:block;width:64px;height:64px;margin:0 auto 28px;border:1px solid var(--border);border-radius:14px}"##,
    r##"h1{margin:0;font-size:24px;line-height:1.25;font-weight:600;letter-spacing:-.025em}"##,
    r##"p{margin:16px 0 0;font-size:14px;line-height:1.65;color:var(--muted)}"##,
    r##"</style></head><body><main>"##
);
