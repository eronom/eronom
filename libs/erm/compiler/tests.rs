use super::*;


#[test]
fn test_function_based_template() {
    let content = r#"
    import Header from './Header.erm';

    export fn page(params) {
        let name = useState('world');
        <h1>Hello {name} from {params.id}</h1>
    }
    <style>
        h1 { color: red; }
    </style>
    "#;
    
    let preprocessed = preprocess_function_template(content).unwrap();
    println!("PREPROCESSED:\n{}", preprocessed);
    assert!(preprocessed.contains("<script>"));
    assert!(preprocessed.contains("let params = useParams();"));
    assert!(preprocessed.contains("let name = useState('world');"));
    assert!(preprocessed.contains("<h1 data-erm-line=\"6\">Hello {name} from {params.id}</h1>"));
    assert!(preprocessed.contains("<style>"));
}

#[test]
fn test_link_compilation() {
    let content = "<Link to=\"/contact\">Contact</Link>";
    let mut visited = std::collections::HashMap::new();
    let mut if_counter = 0;
    let mut for_counter = 0;
    let params = std::collections::HashMap::new();
    let mut state_var_sources = std::collections::HashMap::new();
    let res = process_component_tree(".", content, &mut visited, None, &params, &mut if_counter, &mut for_counter, &mut state_var_sources).unwrap();
    assert!(res.html.contains("<a"));
    assert!(res.html.contains("href=\"/contact\""));
    assert!(res.html.contains(">Contact</a>"));
}

#[test]
fn test_use_state_compilation() {
    let content = r#"
    <script>
        let count = useState(0);
    </script>
    <button onClick={()=>{count++}}>Count {count}</button>
    "#;
    let mut visited = std::collections::HashMap::new();
    let mut if_counter = 0;
    let mut for_counter = 0;
    let params = std::collections::HashMap::new();
    let mut state_var_sources = std::collections::HashMap::new();
    let res = process_component_tree(".", content, &mut visited, None, &params, &mut if_counter, &mut for_counter, &mut state_var_sources).unwrap();
    assert!(res.state_vars.contains(&"count".to_string()));
    let combined = res.scripts.join("\n");
    assert!(combined.contains("useState(0, \"___count\")"));
    assert!(combined.contains("erm.update(count, 1)") || combined.contains("erm.set(count, (erm.get(count) + 1))"));
}

#[test]
fn test_fragment_compilation() {
    let content = r#"
    export fn page(params) {
        let count = useState(0);
        <>
            <h1>Hello from function based template!</h1>
            <p>Current count is: {count}</p>
            <button onClick={() => { count++ }}>Increment</button>
        </>
    }
    "#;
    let mut visited = std::collections::HashMap::new();
    let mut if_counter = 0;
    let mut for_counter = 0;
    let params = std::collections::HashMap::new();
    let mut state_var_sources = std::collections::HashMap::new();
    let res = process_component_tree(".", content, &mut visited, None, &params, &mut if_counter, &mut for_counter, &mut state_var_sources).unwrap();
    assert!(!res.html.contains("<>"));
    assert!(!res.html.contains("</>"));
    assert!(res.html.contains("Hello from function based template!</h1>"));
    assert!(res.html.contains("Increment</button>"));
}

#[test]
fn test_for_loop_compilation() {
    let content = r#"
    <script>
        let items = useState([1, 2, 3]);
    </script>
    @for item, i in items {
        <p>Item key as {i} : {item}</p>
    }
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, true, &params).unwrap();
    println!("{}", res);
    assert!(res.contains("Item key as 0 : 1"));
    assert!(res.contains("() => (erm.get(items))") || res.contains("() => (items.value)"));
    assert!(!res.contains("items.value.value"));
}

#[test]
fn test_contact_page_id() {
    let content = r#"
    <script>
        let isSlowDataLoaded = useState(false);
        let slowMessage = useState('');
    </script>
    <Loading fallback={<div>Loading...</div>}>
        <p>Status: {isSlowDataLoaded ? ('✓ ' + slowMessage) : '⚡ Syncing API Data...'}</p>
    </Loading>
    "#;
    let mut visited = std::collections::HashMap::new();
    let mut if_counter = 0;
    let mut for_counter = 0;
    let params = std::collections::HashMap::new();
    let mut state_var_sources = std::collections::HashMap::new();
    let tree_res = process_component_tree("libs/init/app/pages/contact.erm", &content, &mut visited, None, &params, &mut if_counter, &mut for_counter, &mut state_var_sources).unwrap();
    assert!(!tree_res.html.is_empty());
    let params = std::collections::HashMap::new();
    let res = process_erm_component("libs/init/app/pages/contact.erm", &content, true, &params).unwrap();
    println!("=== CONTACT COMPILED RESULT ===\n{}\n===============================", res);
    assert!(!res.is_empty());
    assert!(!res.contains("Status: false"));
    assert!(res.contains("Status:"));
    assert!(res.contains("⚡ Syncing API Data..."));
}

#[test]
fn test_index_page_compilation() {
    let content = std::fs::read_to_string("libs/init/app/pages/index.erm").unwrap();
    let mut visited = std::collections::HashMap::new();
    let mut if_counter = 0;
    let mut for_counter = 0;
    let params = std::collections::HashMap::new();
    let mut state_var_sources = std::collections::HashMap::new();
    let tree_res = process_component_tree("libs/init/app/pages/index.erm", &content, &mut visited, None, &params, &mut if_counter, &mut for_counter, &mut state_var_sources).unwrap();
    assert!(!tree_res.html.is_empty());
    let res = process_erm_component("libs/init/app/pages/index.erm", &content, true, &params).unwrap();
    assert!(res.contains("Get started by editing"));
    assert!(res.contains("app/pages/index.erm"));
    assert!(res.contains("Documentation"));
    assert!(res.contains("class=\"eds-box eds-p-xl eds-bg-body eds-center eds-w-full eds-min-h-screen\""));
    assert!(res.contains("class=\"eds-card eds-p-2xl eds-max-w-md\""));
}

#[test]
fn test_new_if_syntax_compiler() {
    let content = r#"
    <script>
        let porridge = { temperature: 90 };
    </script>
    @if porridge.temperature > 100 {
        <p>too hot!</p>
    } @else if 80 > porridge.temperature {
        <p>too cold!</p>
    } @else {
        <p>just right!</p>
    }
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    println!("RES HTML:\n{}", res);
    let html_part = res.split("<script type=\"module\" class=\"__erm_script\">").next().unwrap();
    assert!(html_part.contains("just right!"));
    assert!(!html_part.contains("too hot!"));
    assert!(!html_part.contains("too cold!"));
    assert!(res.contains("erm-if-0"));
}

#[test]
fn test_nested_if_syntax_compiler() {
    let content = r#"
    <script>
        let outer = true;
        let inner = false;
    </script>
    @if outer {
        @if inner {
            <p>Inner True</p>
        } @else {
            <p>Inner False</p>
        }
    }
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    println!("NESTED RES:\n{}", res);
    let html_part = res.split("<script type=\"module\" class=\"__erm_script\">").next().unwrap();
    assert!(html_part.contains("Inner False"));
    assert!(!html_part.contains("Inner True"));
    assert!(res.contains("erm-if-0"));
    assert!(res.contains("erm-if-1"));
}

#[test]
fn test_transform_use_effect_fn() {
    assert_eq!(
        transform_use_effect("useEffect(() => { console.log(count); }, [count])"),
        "useEffect(() => { console.log(count); }, () => [count])"
    );
    assert_eq!(
        transform_use_effect("useEffect(() => {}, [])"),
        "useEffect(() => {}, () => [])"
    );
    assert_eq!(
        transform_use_effect("useEffect(() => { const x = [1, 2]; }, [count, x])"),
        "useEffect(() => { const x = [1, 2]; }, () => [count, x])"
    );
}

#[test]
fn test_loading_tag_compilation() {
    let content = r#"
    <script>
        let ready = useState(false);
    </script>
    <Loading fallback={<div>Loading skeleton...</div>}>
        <div>Actual Content Loaded</div>
    </Loading>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("erm-suspense-container"));
    assert!(res.contains("Loading skeleton..."));
    assert!(res.contains("Actual Content Loaded"));
}

#[test]
fn test_fine_grained_reactivity_compilation() {
    let content = r#"
    <script>
        let count = useState(0);
    </script>
    <button onClick={() => { count++ }}>Count {count}</button>
    "#;
    let mut visited = std::collections::HashMap::new();
    let mut if_counter = 0;
    let mut for_counter = 0;
    let params = std::collections::HashMap::new();
    let mut state_var_sources = std::collections::HashMap::new();
    let res = process_component_tree(".", content, &mut visited, None, &params, &mut if_counter, &mut for_counter, &mut state_var_sources).unwrap();
    let combined = res.scripts.join("\n");
    assert!(combined.contains("bindText("));
    assert!(combined.contains("bindEvent("));
    assert!(!combined.contains("window.__erm_bindings"));
    assert!(!combined.contains("window.__erm_events"));
    assert!(!combined.contains("window.__erm_update"));
}

#[test]
fn test_createroot_module_generation() {
    let content = r#"
    <script>
        let count = useState(0);
    </script>
    <h1>Count: {count}</h1>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("createRoot(async (dispose) => {"));
    assert!(res.contains("import {"));
    assert!(res.contains("createSignal"));
    assert!(res.contains("createEffect"));
    assert!(res.contains("bindText"));
    assert!(res.contains("useFetch"));
    assert!(!res.contains("window.__erm_init_reactivity"));
    assert!(!res.contains("window.__erm_update"));
}

#[test]
fn test_use_fetch_and_loading_boundary() {
    let content = r#"
    <script>
        const deal = await useFetch('/api/deal');
    </script>
    <Loading fallback={<div class="skeleton">Loading...</div>}>
        <div class="deal-card">
            <h3>{deal.title}</h3>
            <p>${deal.price}</p>
        </div>
    </Loading>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("createRoot(async (dispose) => {"));
    assert!(res.contains("useFetch(") && res.contains("/api/deal"));
    assert!(res.contains("class=\"erm-suspense-container\""));
    assert!(res.contains("class=\"erm-suspense-fallback\""));
    assert!(res.contains("class=\"erm-suspense-content\""));
    assert!(res.contains("class=\"skeleton\"") && res.contains("Loading..."));
    assert!(res.contains("bindText("));
}

#[test]
fn test_use_fetch_state_extraction_and_injection() {
    let store_content = r#"
    <script>
        export const deal = await useFetch('/api/deal');
    </script>
    "#;
    let extracted = extract_state_variable_init(store_content, "deal");
    assert_eq!(extracted, Some("await useFetch('/api/deal')".to_string()));

    let script = "const deal = await useFetch('/api/deal');";
    let injected = inject_state_name(script, "deal", "store_deal");
    assert!(injected.contains("await useFetch('/api/deal', \"store_deal\")"));

    let script_no_await = "const deal = useFetch('/api/deal');";
    let injected_no_await = inject_state_name(script_no_await, "deal", "store_deal");
    assert!(injected_no_await.contains("await useFetch('/api/deal', \"store_deal\")"));
}

#[test]
fn test_use_fetch_optional_await() {
    let content = r#"
    <script>
        export const deal = useFetch('/api/deal');
    </script>
    <h1>{deal.title}</h1>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("await useFetch("));

    let direct_export = "export const deal = useFetch('/api/deal');";
    let injected = inject_state_name(direct_export, "deal", "store_deal");
    assert!(injected.contains("await useFetch("));
}


#[test]
fn test_clean_blocks_compilation() {
    let content = r#"
    <script>
        let items = useState([1, 2]);
        let show = useState(true);
    </script>
    @if show {
        <p>Visible</p>
    }
    @for item in items {
        <span>Item: {item}</span>
    }
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("renderIf("));
    assert!(res.contains("renderFor("));
    assert!(!res.contains("window.__erm_register_if"));
    assert!(!res.contains("window.__erm_register_for"));
}

#[test]
fn test_eds_valid_primitive_compilation() {
    let content = r#"
    <Box as="nav" direction="row" gap="md" p="md" bg="card" border="subtle">
        <Text as="h1" variant="title-lg" weight="bold" color="primary">Eronom Showcase</Text>
        <Stack gap="sm">
            <Card>
                <Text variant="body" color="secondary">Card Description</Text>
                <Cluster gap="xs" align="center">
                    <Badge status="success">Active</Badge>
                    <Button variant="primary" size="sm">Save</Button>
                </Cluster>
            </Card>
        </Stack>
    </Box>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    println!("EDS COMPILED RES:\n{}", res);

    assert!(res.contains("<nav"));
    assert!(res.contains("class=\"eds-box eds-row eds-gap-md eds-p-md eds-bg-card eds-border-subtle\""));
    assert!(res.contains("<h1"));
    assert!(res.contains("class=\"eds-text eds-variant-title-lg eds-color-primary eds-weight-bold\""));
    assert!(res.contains("class=\"eds-card\""));
    assert!(res.contains("class=\"eds-badge eds-badge-success\""));
    assert!(res.contains("class=\"eds-btn eds-btn-primary eds-btn-sm\""));
    assert!(res.contains("</nav>"));
    assert!(res.contains("</h1>"));

    // Check light-dark() CSS variables
    assert!(res.contains("color-scheme: light dark;"));
    assert!(res.contains("--eds-bg-card: light-dark("));
    assert!(res.contains("--eds-text-primary: light-dark("));
}

#[test]
fn test_eds_invalid_token_rejection() {
    let content = r#"
    <Box p="17px">
        <Text>Hello</Text>
    </Box>
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component(".", content, false, &params);
    assert!(err.is_err());
    let err_msg = err.err().unwrap().to_string();
    assert!(err_msg.contains("Invalid spacing token '17px' on <Box>"));

    let content_bad_bg = r#"
    <Box bg="neon-pink">
        <Text>Hello</Text>
    </Box>
    "#;
    let err_bg = process_erm_component(".", content_bad_bg, false, &params);
    assert!(err_bg.is_err());
    let err_bg_msg = err_bg.err().unwrap().to_string();
    assert!(err_bg_msg.contains("Invalid background color token 'neon-pink' on <Box>"));

    let content_bad_variant = r#"
    <Text variant="gigantic">Hello</Text>
    "#;
    let err_var = process_erm_component(".", content_bad_variant, false, &params);
    assert!(err_var.is_err());
    let err_var_msg = err_var.err().unwrap().to_string();
    assert!(err_var_msg.contains("Invalid typography variant 'gigantic' on <Text>"));
}

#[test]
fn test_eds_bare_div_allowed() {
    let mut attrs = std::collections::HashMap::new();
    attrs.insert("class".to_string(), "\"p-4\"".to_string());
    let res = crate::compiler::eds::validate_tag("div", &attrs, "test.erm", 10);
    assert!(res.is_ok());
}

#[test]
fn test_eds_demo_page_compilation() {
    let demo_path = std::path::Path::new("testp/app/pages/eds-demo.erm");
    if demo_path.exists() {
        let content = std::fs::read_to_string(demo_path).unwrap();
        let params = std::collections::HashMap::new();
        let res = process_erm_component("testp/app/pages/eds-demo.erm", &content, false, &params).unwrap();
        println!("COMPILED EDS DEMO RES:\n{}", res);
        assert!(res.contains("class=\"eds-box"));
        assert!(res.contains("class=\"eds-card\""));
        assert!(res.contains("class=\"eds-btn"));
        assert!(res.contains("class=\"eds-badge"));
        assert!(res.contains("color-scheme: light dark;"));
    }
}

#[test]
fn test_eds_center_and_layout_enhancements() {
    let content = r#"
    <Center as="main" screen p="xl" bg="canvas">
        <Card maxW="md" p="2xl">
            <Stack gap="md" align="center">
                <Badge status="info">Eronom ⚡ v0.9</Badge>
                <Text as="h1" variant="title-lg" weight="bold" color="primary">Title</Text>
            </Stack>
        </Card>
    </Center>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    println!("EDS CENTER COMPILED RES:\n{}", res);

    assert!(res.contains("<main"));
    assert!(res.contains("class=\"eds-box eds-p-xl eds-bg-canvas eds-center eds-w-full eds-min-h-screen\""));
    assert!(res.contains("class=\"eds-card eds-p-2xl eds-max-w-md\""));
    assert!(res.contains("class=\"eds-box eds-col eds-gap-md eds-align-center\""));
    assert!(res.contains("class=\"eds-badge eds-badge-info\""));
    assert!(res.contains("class=\"eds-text eds-variant-title-lg eds-color-primary eds-weight-bold\""));
    assert!(res.contains("</main>"));
    assert!(res.contains(".eds-center { display: flex; align-items: center; justify-content: center; }"));
    assert!(res.contains(".eds-min-h-screen { min-height: 100dvh; }"));
    assert!(res.contains(".eds-max-w-md { max-width: 38rem; width: 100%; }"));
}

#[test]
fn test_eds_typography_props() {
    let content = r#"
    <Stack gap="md" align="center" ta="center">
        <Badge status="info" tt="uppercase">Eronom ⚡ v0.9</Badge>
        <Text as="h1" fz="title-lg" fw="bold" c="primary">Title</Text>
        <Text fz="lg" fw={700} c="dimmed" tt="uppercase" td="underline">Typography Style 1</Text>
        <Text fz={18} fw="semibold" c="blue" ta="center">Typography Style 2</Text>
        <Button variant="primary" size="md" tt="uppercase" td="none" fw="bold">Click Me</Button>
    </Stack>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    println!("EDS TYPOGRAPHY RES:\n{}", res);

    assert!(res.contains("class=\"eds-box eds-col eds-gap-md eds-align-center eds-text-center\""));
    assert!(res.contains("class=\"eds-badge eds-badge-info eds-tt-uppercase\""));
    assert!(res.contains("class=\"eds-text eds-fz-3xl eds-color-primary eds-weight-bold\""));
    assert!(res.contains("class=\"eds-text eds-fz-lg eds-color-dimmed eds-weight-bold eds-tt-uppercase eds-td-underline\""));
    assert!(res.contains("class=\"eds-text eds-fz-lg eds-color-blue eds-weight-semibold eds-text-center\""));
    assert!(res.contains("class=\"eds-btn eds-btn-primary eds-btn-md eds-tt-uppercase eds-td-none eds-weight-bold\""));

    assert!(res.contains(".eds-fz-lg { font-size: 1.125rem; line-height: 1.75rem; }"));
    assert!(res.contains(".eds-color-dimmed { color: var(--eds-text-dimmed); }"));
    assert!(res.contains(".eds-color-blue { color: var(--eds-text-blue); }"));
    assert!(res.contains(".eds-tt-uppercase { text-transform: uppercase; }"));
    assert!(res.contains(".eds-td-underline { text-decoration: underline; }"));
    assert!(res.contains(".eds-text-center { text-align: center; }"));
}

#[test]
fn test_eds_style_props_and_primitives() {
    let content = r#"
    <Center as="main" screen p="xl" bg="canvas">
        <Card maw="md" p="2xl">
            <Stack gap="md" align="center" ta="center">
                <Badge status="info">Eronom ⚡ v0.9</Badge>
                <Title order="1" fz="3xl" fw="bold" c="primary">
                    Get started by editing<br />
                    <Code>app/pages/index.erm</Code>
                </Title>
                <Text c="secondary">
                    Save and see changes instantly.
                </Text>
                <Group gap="md" align="center" mt="md">
                    <Button as="a" href="https://github.com/eronom/eronom" variant="primary" size="md" px="xl" py="sm">
                        Documentation &rarr;
                    </Button>
                    <Button as="a" href="https://github.com/eronom/eronom" variant="secondary" size="md" px="xl" py="sm">
                        Explore Templates
                    </Button>
                </Group>
            </Stack>
        </Card>
    </Center>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    println!("EDS STYLE PROPS RES:\n{}", res);

    // Primitives compile to clean semantic HTML without style=
    assert!(res.contains("class=\"eds-box eds-p-xl eds-bg-canvas eds-center eds-w-full eds-min-h-screen\""));
    assert!(res.contains("class=\"eds-card eds-p-2xl eds-max-w-md\""));
    assert!(res.contains("class=\"eds-box eds-col eds-gap-md eds-align-center eds-text-center\""));
    assert!(res.contains("class=\"eds-badge eds-badge-info\""));
    assert!(res.contains("class=\"eds-title eds-fz-3xl eds-weight-bold eds-color-primary\""));
    assert!(res.contains("class=\"eds-code\">app/pages/index.erm</code>"));
    assert!(res.contains("class=\"eds-box eds-row eds-wrap eds-gap-md eds-align-center eds-mt-md\""));
    assert!(res.contains("class=\"eds-btn eds-btn-primary eds-btn-md eds-px-xl eds-py-sm\""));
    assert!(res.contains("class=\"eds-btn eds-btn-secondary eds-btn-md eds-px-xl eds-py-sm\""));
    assert!(res.contains("<h1"));
    assert!(res.contains("<code"));

    // Generated CSS
    assert!(res.contains(".eds-mt-md { margin-top: var(--eds-space-md); }"));
    assert!(res.contains(".eds-code {"));
    assert!(res.contains(".eds-title {"));
    assert!(res.contains(".eds-max-w-md { max-width: 38rem; width: 100%; }"));
    assert!(res.contains(".eds-maw-md { max-width: 38rem; width: 100%; }"));

    // Zero style= attributes
    assert!(!res.contains("style="));
}

#[test]
fn test_eds_custom_spacing_props() {
    let content = r#"
    <Box px="30px" py="15px">
        <Button variant="primary" size="md" px="24px" py="10px">Pixel Values</Button>
        <Button variant="secondary" size="md" px="1.5rem" py="0.6rem">Rem Values</Button>
        <Button variant="subtle" size="md" px="20" py="12">Numeric Values</Button>
        <Button variant="primary" size="md" px="xl" py="8px">Mixed Token And Custom</Button>
        <Badge status="info" px="12px" py="4px">Custom Badge</Badge>
    </Box>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    println!("EDS CUSTOM SPACING RES:\n{}", res);

    assert!(res.contains("style=\"padding-left: 30px; padding-right: 30px; padding-top: 15px; padding-bottom: 15px;\""));
    assert!(res.contains("style=\"padding-left: 24px; padding-right: 24px; padding-top: 10px; padding-bottom: 10px;\""));
    assert!(res.contains("style=\"padding-left: 1.5rem; padding-right: 1.5rem; padding-top: 0.6rem; padding-bottom: 0.6rem;\""));
    assert!(res.contains("style=\"padding-left: 20px; padding-right: 20px; padding-top: 12px; padding-bottom: 12px;\""));
    assert!(res.contains("class=\"eds-btn eds-btn-primary eds-btn-md eds-px-xl\" style=\"padding-top: 8px; padding-bottom: 8px;\""));
    assert!(res.contains("class=\"eds-badge eds-badge-info\" style=\"padding-left: 12px; padding-right: 12px; padding-top: 4px; padding-bottom: 4px;\">Custom Badge</span>"));

    // Validation rejection of invalid value
    let invalid_content = r#"
    <Button px="not-a-spacing-val">Invalid</Button>
    "#;
    let err = process_erm_component(".", invalid_content, false, &params);
    assert!(err.is_err());
    let err_msg = err.err().unwrap().to_string();
    assert!(err_msg.contains("Invalid spacing token or value 'not-a-spacing-val' on <Button>"));
}

#[test]
fn test_eds_button_color_prop() {
    let content = r##"
    <Box>
        <Button color="violet" size="md">Violet Button</Button>
        <Button color="#7c3aed" size="md">Hex Button</Button>
        <Button as="a" href="https://github.com/eronom/eronom" color="teal" size="md">Teal Anchor</Button>
        <Button color="orange" variant="subtle">Subtle Orange</Button>
        <Button color="yellow">Yellow Button</Button>
        <Button color="violet" c="black">Violet Custom Text</Button>
    </Box>
    "##;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();

    // 1. Palette color: violet -> #7950f2, white text
    assert!(res.contains("background-color: #7950f2"));
    assert!(res.contains("border-color: #7950f2"));
    assert!(res.contains("color: #ffffff;"));

    // 2. Custom hex color: #7c3aed
    assert!(res.contains("background-color: #7c3aed"));
    assert!(res.contains("border-color: #7c3aed"));

    // 3. Polymorphic 'as="a"' renders <a> tag with teal -> #12b886
    assert!(res.contains("<a "));
    assert!(res.contains("background-color: #12b886"));
    assert!(res.contains("Teal Anchor</a>"));

    // 4. Subtle variant sets text color only
    assert!(res.contains("eds-btn-subtle"));
    assert!(res.contains("color: #fd7e14;"));

    // 5. Yellow button has dark text contrast (#1a1a1a)
    assert!(res.contains("background-color: #fab005"));
    assert!(res.contains("color: #1a1a1a;"));

    // 6. Explicit c="black" text color override
    assert!(res.contains("color: black;"));

    // 7. Validation rejection of invalid color
    let invalid_content = r#"
    <Button color="not-a-valid-color-xyz">Invalid Color</Button>
    "#;
    let err = process_erm_component(".", invalid_content, false, &params);
    assert!(err.is_err());
    let err_msg = err.err().unwrap().to_string();
    assert!(err_msg.contains("Invalid color token or CSS color"));
    assert!(err_msg.contains("not-a-valid-color-xyz"));
}

#[test]
fn test_ast_reactivity_in_erm_components() {
    let content = r#"
    <script>
        let count = useState(0);
    </script>
    <div>
        <h1>{"Total count: " + count}</h1>
        <button onclick={() => update({ count: 10 })}>Update</button>
    </div>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    // 1. Literal string inside expression must NOT have .value inserted
    assert!(res.contains("\"Total count: \""));
    assert!(!res.contains("Total count.value"));

    // 2. Object key 'count' in event handler must NOT have .value inserted
    assert!(res.contains("count: 10"));
    assert!(!res.contains("count.value: 10"));

    // 3. State variable reference gets erm.get(count)
    assert!(res.contains("erm.get(count)"));
}

#[test]
fn test_render_params_ssr_and_client_bindings() {
    let content = r#"
    <div class="deal-card">
        <h3>{title}</h3>
        <span>${price}</span>
        <span>${originalPrice}</span>
        <span>-{discount}% OFF</span>
    </div>
    "#;
    let mut params = std::collections::HashMap::new();
    params.insert("title".to_string(), "Apex Pro Keyboard".to_string());
    params.insert("price".to_string(), "189".to_string());
    params.insert("originalPrice".to_string(), "269".to_string());
    params.insert("discount".to_string(), "30".to_string());

    let res = process_erm_component(".", content, false, &params).unwrap();

    // 1. SSR spans should be populated with the param values
    assert!(res.contains("Apex Pro Keyboard"), "Expected SSR HTML to contain title");
    assert!(res.contains("189"), "Expected SSR HTML to contain price");
    assert!(res.contains("269"), "Expected SSR HTML to contain originalPrice");
    assert!(res.contains("30"), "Expected SSR HTML to contain discount");

    // 2. Client script declarations should define each param from __params
    assert!(res.contains("let originalPrice = __params[\"originalPrice\"];"));
    assert!(res.contains("let price = __params[\"price\"];"));
    assert!(res.contains("let title = __params[\"title\"];"));
    assert!(res.contains("let discount = __params[\"discount\"];"));
    assert!(res.contains("setParams({"));
    assert!(res.contains("let __params = useParams();"));
}

#[test]
fn test_template_cloning_and_node_primitives_availability() {
    let content = r#"
    <script>
        let count = 0;
    </script>
    <button on:click={() => count++}>{count}</button>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("template, child, sibling"));
    assert!(res.contains("ifBlock, eachBlock"));
    assert!(res.contains("createHmrProxy"));
}

#[test]
fn test_at_for_and_empty_directive() {
    let content_with_items = r#"
    <script>
        let todos = useState(["Task A", "Task B"]);
    </script>
    <ul>
        @for todo in todos {
            <li>{todo}</li>
        } @empty {
            <li>No todos yet</li>
        }
    </ul>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content_with_items, false, &params).unwrap();
    assert!(res.contains("Task A"));
    assert!(res.contains("Task B"));
    assert!(res.contains(">Task A</li>"));
    assert!(res.contains("renderFor("));

    // Test with empty array
    let content_empty = r#"
    <script>
        let todos = useState([]);
    </script>
    <ul>
        @for todo in todos {
            <li>{todo}</li>
        } @empty {
            <li>No todos yet</li>
        }
    </ul>
    "#;
    let res_empty = process_erm_component(".", content_empty, false, &params).unwrap();
    assert!(res_empty.contains(">No todos yet</li>"));
    assert!(res_empty.contains("renderFor("));
}

#[test]
fn test_expression_mapping_desugaring() {
    let content = r#"
    <script>
        let names = useState(["Alpha", "Beta"]);
    </script>
    <div>
        {names.map(name => (
            <p>{name}</p>
        ))}
    </div>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("Alpha</p>"));
    assert!(res.contains("Beta</p>"));
    assert!(res.contains("renderFor("));
    assert!(!res.contains("@<span")); // Ensure @ was cleanly stripped
}

#[test]
fn test_bare_script_rejection_with_helpful_message() {
    let content = r#"
    const num = useState(5);
    const name = useState("Vishnu");

    <h1>Hello {name}</h1>
    <p>Num is {num}</p>
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component("test.erm", content, false, &params).unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.contains("Bare variable declaration detected in template markup: 'const num'"));
    assert!(err_msg.contains("<script>"));
}

#[test]
fn test_use_style_compile_time_extraction() {
    let content = r#"
    <script>
        const style = useStyle({
            card: {
                color: "red",
                padding: "10px",
                border: "1px solid black",
                borderRadius: "5px"
            }
        });
    </script>
    <div class={style.card}>
        <p>Card Content</p>
    </div>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains(".erm-card-"));
    assert!(res.contains("border-radius: 5px;"));
    assert!(res.contains("color: red;"));
    assert!(res.contains("padding: 10px;"));
    assert!(res.contains("class=\"erm-card-"));
}

#[test]
fn test_user_index_erm_syntax() {
    let content = r#"
    <script>
    const num = useState(5);
    const name = useState("Vishnu");
    const names = ["name1", "name2", "name3", "name4"];
    </script>

    <button onClick={() => {}}></button>
    <h1>hello {name}</h1>

    {names.map(n => (
        <p>{n}</p>
    ))}
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("Vishnu"));
    assert!(res.contains("name1</p>"));
    assert!(res.contains("name4</p>"));
}

#[test]
fn test_full_ermsyntax_file_compilation() {
    let file_path = "ermsyntax/index.erm";
    if let Ok(content) = std::fs::read_to_string(file_path) {
        let params = std::collections::HashMap::new();
        let res = process_erm_component(file_path, &content, false, &params).unwrap();
        assert!(res.contains("hello"));
        assert!(res.contains("function TodoList"));
        assert!(res.contains("function Counter"));
        assert!(res.contains("function Card"));
        assert!(res.contains(".erm-card-"));
        assert!(res.contains("name1</p>"));
        assert!(res.contains("name4</p>"));
    }
}

#[test]
fn test_same_file_sub_component_rendering() {
    let content = r##"
    <div class="page">
        <h1>Dashboard</h1>
        <CardBadge title="Alpha" />
        <CardBadge title="Beta" />
    </div>

    export function CardBadge({ title }: { title: string }) {
        const badgeStyle = useStyle({
            pill: {
                padding: "4px 8px",
                borderRadius: "12px",
                color: "#1e40af"
            }
        })

        <span class={badgeStyle.pill}>Badge: {title}</span>
    }
    "##;
    let params = std::collections::HashMap::new();
    let res = process_erm_component("app/pages/dashboard.erm", content, false, &params).unwrap();
    assert!(res.contains("Dashboard</h1>"));
    assert!(res.contains(".erm-pill-"));
    assert!(res.contains("class=\"erm-pill-"));
    assert!(res.contains("Badge: <span"));
}

#[test]
fn test_full_newr_compilation() {
    let content = r##"
<script>
const name = useState("Vishnu");
const count = useState(0);
const todos = useState([
    { id: 1, text: "Explore new syntax" },
    { id: 2, text: "Build with Eronom" }
]);

function formatCurrency(amount) {
    return "$" + amount.toFixed(2);
}

const styles = useStyle({
    container: {
        padding: "24px"
    },
    header: {
        fontSize: "28px"
    }
});
</script>

<div class={styles.container}>
    <h1 class={styles.header}>Welcome, {name}!</h1>
    <CardBadge />
</div>

export function CardBadge() {
    const price = useState(49.99);
    const cardStyle = useStyle({
        badge: {
            color: "#3730a3"
        }
    });
    <p>Unit Price: {formatCurrency(price)}</p>
    <div>
        <span class={cardStyle.badge}>Sub-component Badge</span>
    </div>
}
    "##;
    let params = std::collections::HashMap::new();
    let res = process_erm_component("newr.erm", content, false, &params).unwrap();
    assert!(res.contains("Welcome, <span"));
    assert!(res.contains(".erm-container-"));
    assert!(res.contains("Sub-component Badge"));
    assert!(res.contains(".erm-badge-"));
}

#[test]
fn test_bare_if_rejection_with_helpful_message() {
    let content = r#"
    <div>
        if count > 5 {
            <p>High</p>
        } else {
            <p>Low</p>
        }
    </div>
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component("test.erm", content, false, &params).unwrap_err();
    let err_msg = err.to_string();
    println!("ACTUAL ERR MSG:\n{}", err_msg);
    assert!(err_msg.contains("Bare 'if' block detected in template markup"));
    assert!(err_msg.contains("@if"));
    assert!(err_msg.contains("> 3 |"));
    assert!(err_msg.contains("^^"));
}

#[test]
fn test_bare_for_rejection_with_helpful_message() {
    let content = r#"
    <ul>
        for item in items {
            <li>{item}</li>
        }
    </ul>
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component("test.erm", content, false, &params).unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.contains("Bare 'for' loop detected in template markup"));
    assert!(err_msg.contains("@for"));
    assert!(err_msg.contains("> 3 |"));
    assert!(err_msg.contains("^^^"));
}

#[test]
fn test_bare_else_rejection_with_helpful_message() {
    let content = r#"
    <div>
        @if count > 5 {
            <p>High</p>
        } else {
            <p>Low</p>
        }
    </div>
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component("test.erm", content, false, &params).unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.contains("Bare 'else' detected in template markup"));
    assert!(err_msg.contains("@else"));
}

#[test]
fn test_bare_map_rejection_with_helpful_message() {
    let content = r#"
    <div>
        todos.map(todo => <p>{todo.text}</p>)
    </div>
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component("test.erm", content, false, &params).unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.contains("Array mapping 'todos.map(...)' was found outside expression braces"));
    assert!(err_msg.contains("{todos.map(...)}"));
}

#[test]
fn test_bare_function_rejection_with_helpful_message() {
    let content = r#"
    <div>
        <h1>My Page</h1>
    </div>

    function formatCurrency(amount) {
        return "$" + amount.toFixed(2);
    }

    <p>Price: {formatCurrency(price)}</p>
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component("test.erm", content, false, &params).unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.contains("Bare function declaration detected in template markup: 'function formatCurrency'"));
    assert!(err_msg.contains("<script>"));
}

#[test]
fn test_bare_variable_rejection_with_helpful_message() {
    let content = r#"
    <div>
        <h1>My Page</h1>
    </div>

    const discount = 15;

    <p>Discount: {discount}%</p>
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component("test.erm", content, false, &params).unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.contains("Bare variable declaration detected in template markup: 'const discount'"));
    assert!(err_msg.contains("<script>"));
}

#[test]
fn test_bare_exported_function_helper_rejection() {
    let content = r#"
    <div>
        <h1>My Page</h1>
    </div>

    export function formatCurrency(amount) {
        return "$" + amount.toFixed(2);
    }
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component("test.erm", content, false, &params).unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.contains("Bare function declaration detected in template markup: 'export function formatCurrency'"));
    assert!(err_msg.contains("<script>"));
}

#[test]
fn test_bare_import_and_export_rejection() {
    let content1 = r#"
    import { something } from "./lib";
    <div>Hello</div>
    "#;
    let params = std::collections::HashMap::new();
    let err1 = process_erm_component("test.erm", content1, false, &params).unwrap_err();
    assert!(err1.to_string().contains("Bare import statement detected outside of <script> tag"));

    let content2 = r#"
    export const PI = 3.14159;
    <div>Hello</div>
    "#;
    let err2 = process_erm_component("test.erm", content2, false, &params).unwrap_err();
    assert!(err2.to_string().contains("Bare export statement detected outside of <script> tag"));
}

#[test]
fn test_template_markup_comments_stripped() {
    let content = r#"
    <script>
    const title = useState("Hello");
    </script>

    // 1. Header Section
    <header>
        <h1>{title}</h1>
        // Sub-header comment
        <p>Subtitle</p>
    </header>

    /* Block comment in markup */
    <main>
        {/* JSX style comment */}
        <p>Main content</p>
    </main>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component("test.erm", content, false, &params).unwrap();
    assert!(!res.contains("// 1. Header Section"));
    assert!(!res.contains("// Sub-header comment"));
    assert!(!res.contains("Block comment in markup"));
    assert!(!res.contains("JSX style comment"));
    assert!(res.contains("<header"));
    assert!(res.contains("Subtitle"));
    assert!(res.contains("Main content"));
}

#[test]
fn test_raw_html_in_interpolation_rejection() {
    let content = r#"
    <div>
        { <p>Invalid raw markup in interpolation</p> }
    </div>
    "#;
    let params = std::collections::HashMap::new();
    let err = process_erm_component("test.erm", content, false, &params).unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.contains("contains raw HTML markup '<...>'"));
}

#[test]
fn test_english_prose_not_parsed_as_control_flow() {
    let content = r#"
    <section>
        <p>Search for discounts if available and save today!</p>
        <p>Wait for 5 minutes if you can.</p>
    </section>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("Search for discounts if available and save today!"));
    assert!(res.contains("Wait for 5 minutes if you can."));
    assert!(!res.contains("renderIf("));
    assert!(!res.contains("renderFor("));
}

#[test]
fn test_multiline_less_than_in_script_tag() {
    let content = r#"
    <script>
    const minThreshold = 100;
    const isLow = (
        < minThreshold
    );
    const limit = 50;
    const isBelow =
        < limit;
    </script>

    <h1>Threshold Status</h1>
    <p>Status: OK</p>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("Threshold Status"));
    assert!(res.contains("< minThreshold"));
    assert!(res.contains("< limit"));
}

#[test]
fn test_multiline_less_than_in_local_component() {
    let content = r#"
    <main>
        <StatusCard />
    </main>

    export function StatusCard(props) {
        const threshold = 10;
        const isAlert = (
            < threshold
        );
        return <div class="status">Alert Level</div>;
    }
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("Alert Level"));
    assert!(res.contains("<main"));
}

#[test]
fn test_scanner_helpers_coverage() {
    use super::utils::{
        extract_state_variable_init, find_fn_headers, is_js_var_declared, match_attr_brace,
        parse_import_default, parse_import_named, parse_tag_attributes, scan_state_decls,
        scope_component_ids, scope_instance_ids, strip_leading_export,
    };

    assert_eq!(match_attr_brace("data-id={x}"), Some("data-id"));
    assert_eq!(match_attr_brace("onClick={() => {}}"), Some("onClick"));
    assert_eq!(match_attr_brace("class=\"btn\""), None);

    let attrs = parse_tag_attributes("Input label=\"Name\" count={n} raw=42 disabled");
    assert_eq!(attrs.get("label").map(String::as_str), Some("() => \"Name\""));
    assert_eq!(attrs.get("count").map(String::as_str), Some("() => (n)"));
    assert_eq!(attrs.get("raw").map(String::as_str), Some("() => (42)"));
    assert!(!attrs.contains_key("disabled"));

    assert_eq!(
        parse_import_default("import Header from './Header.erm';"),
        Some(("Header", "./Header.erm"))
    );
    assert_eq!(
        parse_import_named("import { count, Card } from '@components/Card.erm';"),
        Some(("count, Card", "@components/Card.erm"))
    );
    assert_eq!(strip_leading_export("  export const x = 1;").as_ref(), "  const x = 1;");

    let script = "outlet = useState(0);\nconst count = useState(1, 'k');\nlet user = await useFetch('/me');";
    let decls = scan_state_decls(script);
    assert_eq!(decls.len(), 2);
    assert_eq!(decls[0].var_name, "count");
    assert_eq!(decls[1].var_name, "user");
    assert!(decls[1].is_fetch);
    assert_eq!(extract_state_variable_init(script, "count").as_deref(), Some("1"));
    assert_eq!(extract_state_variable_init(script, "user").as_deref(), Some("await useFetch('/me')"));

    assert!(is_js_var_declared("let a = 1; const b = 2;", "b"));
    assert!(!is_js_var_declared("let fooBar = 1; bar;", "foo"));

    let hdrs = find_fn_headers("  export fn Card(\n    props: Props\n  ): string {\n    return <div/>;\n  }", true);
    assert_eq!(hdrs.len(), 1);
    assert_eq!(hdrs[0].name, "Card");

    let mut html = "<div id=\"box\" data-id=\"raw\"><span id='lbl'></span></div>".to_string();
    let mut scripts = vec!["document.getElementById(\"box\"); get('lbl');".to_string()];
    scope_component_ids(&mut html, &mut scripts);
    assert!(html.contains("id=\"__erm_anchor_id_prefix__box\""));
    assert!(html.contains("data-id=\"raw\""));
    assert!(scripts[0].contains("anchorId + \"box\""));
    assert!(scripts[0].contains("anchorId + 'lbl'"));

    let mut html2 = "<div id=\"item\"></div>".to_string();
    let mut scripts2 = vec!["get(\"item\")".to_string()];
    scope_instance_ids(&mut html2, &mut scripts2, "p0_");
    assert!(html2.contains("id=\"p0_item\""));
    assert!(scripts2[0].contains("\"p0_item\""));
}

#[test]
fn test_use_style_comma_css_values_and_static_inlining() {
    let content = r#"
    <script>
        const style = useStyle({
            card: {
                backgroundColor: "rgba(0, 0, 0, 0.25)",
                boxShadow: "0 4px 12px rgba(0, 0, 0, 0.1), 0 1px 3px rgba(0, 0, 0, 0.08)",
                color: "var(--eds-text-primary, #111)"
            }
        });
    </script>
    <div class="{style.card} extra">
        <p>The style text stays intact</p>
    </div>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("background-color: rgba(0, 0, 0, 0.25);"));
    assert!(res.contains("box-shadow: 0 4px 12px rgba(0, 0, 0, 0.1), 0 1px 3px rgba(0, 0, 0, 0.08);"));
    assert!(res.contains("color: var(--eds-text-primary, #111);"));
    assert!(res.contains("class=\"erm-card-"));
    assert!(res.contains(" extra\""));
    assert!(!res.contains("let style =") && !res.contains("const style ="));
}

#[test]
fn test_use_style_multiple_local_components_no_var_collision() {
    let content = r#"
    <script>
        const style = useStyle({
            page: {
                padding: "8px"
            }
        });
    </script>
    <main class={style.page}>
        <MyCard />
        <MyTag />
    </main>

    export function MyCard() {
        const style = useStyle({
            box: {
                padding: "16px"
            }
        });
        <div class={style.box}>Card</div>
    }

    export function MyTag() {
        const style = useStyle({
            tag: {
                color: "blue"
            }
        });
        <span class={style.tag}>Tag</span>
    }
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("class=\"erm-page-"));
    assert!(res.contains("class=\"erm-box-"));
    assert!(res.contains("class=\"erm-tag-"));
    assert!(!res.contains("erm-page-\"" ) || res.contains("class=\"erm-page-"));
    // Top-level `const style` and resolved local-component `sub_scripts` style declarations are stripped
    // (only uncalled JS function wrappers from extract_exported_function_components keep function-scoped `style`).
    assert!(!res.contains("erm-page-\"\n}"));
}

#[test]
fn test_use_style_dynamic_reference_preserves_declaration() {
    let content = r#"
    <script>
        const active = useState(true);
        const style = useStyle({
            on: { color: "green" },
            off: { color: "gray" }
        });
    </script>
    <div class={active ? style.on : style.off}>Status</div>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains(".erm-on-"));
    assert!(res.contains(".erm-off-"));
    assert!(res.contains("style"));
}

#[test]
fn test_standalone_uppercase_function_component_uses_useprops() {
    let comp_src = r#"
    export function Badge(props) {
        <span>{props.label || "Default"}</span>
    }
    "#;
    let preprocessed = preprocess_function_template(comp_src).unwrap();
    assert!(preprocessed.contains("let props = useProps();"));
    assert!(!preprocessed.contains("useParams()"));

    let page_src = r#"
    export fn page(params) {
        <h1>{params.id}</h1>
    }
    "#;
    let page_preprocessed = preprocess_function_template(page_src).unwrap();
    assert!(page_preprocessed.contains("let params = useParams();"));
}

#[test]
fn test_custom_component_slot_wrapperless_ssr_and_zero_js() {
    let temp_dir = std::env::temp_dir().join(format!(
        "eronom_phase2_static_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(temp_dir.join("components")).unwrap();
    std::fs::create_dir_all(temp_dir.join("pages")).unwrap();

    let card_erm = r#"
export function Card(props) {
    const style = useStyle({
        card: {
            borderRadius: "12px",
            border: "1px solid #333"
        }
    });

    <div class="{style.card} {props.class || ''}" data-pad="{props.p || 'md'}">
        <slot />
    </div>
}
"#;
    std::fs::write(temp_dir.join("components/Card.erm"), card_erm).unwrap();

    let page_erm = r#"
<script>
import Card from '../components/Card.erm';
</script>

<Card p="24px" class="featured">
    <h2>Title</h2>
    <p>Pure static HTML body</p>
</Card>
"#;
    let page_path = temp_dir.join("pages/index.erm");
    std::fs::write(&page_path, page_erm).unwrap();

    let params = std::collections::HashMap::new();
    let res = process_erm_component(page_path.to_str().unwrap(), page_erm, true, &params).unwrap();

    assert!(!res.contains("erm-anchor"), "Wrapper div erm-anchor must not be emitted:\n{}", res);
    assert!(res.contains(".erm-card-"));
    assert!(res.contains("featured"));
    assert!(res.contains("data-pad=\"24px\""));
    assert!(res.contains(">Title</h2>"));
    assert!(res.contains(">Pure static HTML body</p>"));
    assert!(!res.contains("<script"), "Static page with static Card.erm must ship zero JS: {}", res);

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_custom_component_slotted_reactive_child_keeps_parent_reactivity() {
    let temp_dir = std::env::temp_dir().join(format!(
        "eronom_phase2_slot_react_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(temp_dir.join("components")).unwrap();
    std::fs::create_dir_all(temp_dir.join("pages")).unwrap();

    let card_erm = r#"
export function Card(props) {
    const style = useStyle({
        card: { padding: "16px" }
    });
    <section class={style.card}>
        <slot />
    </section>
}
"#;
    std::fs::write(temp_dir.join("components/Card.erm"), card_erm).unwrap();

    let page_erm = r#"
<script>
    let count = useState(0);
</script>
<Card>
    <p id="counter-out">Count: {count}</p>
    <button on:click={() => count++}>Increment</button>
</Card>
"#;
    let page_path = temp_dir.join("pages/index.erm");
    std::fs::write(&page_path, page_erm).unwrap();

    let params = std::collections::HashMap::new();
    let res = process_erm_component(page_path.to_str().unwrap(), page_erm, true, &params).unwrap();

    assert!(!res.contains("erm-anchor"), "erm-anchor emitted:\n{}", res);
    assert!(!res.contains("async function Card"), "Static Card.erm should not emit Card JS wrapper");
    assert!(res.contains("<section"));
    assert!(res.contains("id=\"counter-out\""));
    assert!(res.contains("bindText("));
    assert!(res.contains("bindEvent("));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_reactive_aria_and_boolean_attribute_bindings() {
    let content_closed = r#"
    <script>
        let open = useState(false);
    </script>
    <button aria-expanded={open} on:click={() => open = !open}>Toggle</button>
    <div id="panel" hidden={!open} class="box {open ? 'is-open' : ''}">Panel</div>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content_closed, false, &params).unwrap();

    assert!(res.contains("aria-expanded=\"false\""), "Expected initial aria-expanded=\"false\":\n{}", res);
    assert!(res.contains("id=\"panel\" hidden"), "Expected SSR boolean hidden attribute when !open is true:\n{}", res);
    assert!(!res.contains("hidden=\"false\""), "Boolean attribute must never render hidden=\"false\"");
    assert!(res.contains("bindAttr(") && res.contains("\"aria-expanded\""));
    assert!(res.contains("bindAttr(\"panel\", \"hidden\""));
    assert!(res.contains("bindAttr(\"panel\", \"class\""));
    assert!(res.contains("bindEvent(") && res.contains("\"click\""));
    assert!(!res.contains("/modules/erm/a11y.js"), "Pages without a11y binders must not import a11y.js");

    let content_open = r#"
    <script>
        let open = useState(true);
    </script>
    <div id="panel" hidden={!open}>Visible</div>
    "#;
    let res_open = process_erm_component(".", content_open, false, &params).unwrap();
    let open_body = res_open
        .split("<body>")
        .nth(1)
        .unwrap()
        .split("<script")
        .next()
        .unwrap();
    assert!(!open_body.contains("hidden"), "SSR hidden={{!open}} when open=true must omit hidden in body:\n{}", open_body);
}

#[test]
fn test_conditional_a11y_module_import_when_bind_dialog_used() {
    let content = r#"
    <script>
        let open = useState(false);
        onMount(() => {
            bindDialog({
                trigger: "dlg-btn",
                panel: "dlg-panel",
                title: "dlg-title",
                isOpen: () => open,
                onClose: () => { open = false; }
            });
        });
    </script>
    <button id="dlg-btn" on:click={() => open = true}>Open</button>
    <div id="dlg-panel" hidden={!open}>
        <h2 id="dlg-title">Confirm</h2>
    </div>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();
    assert!(res.contains("import { bindDialog } from '/modules/erm/a11y.js';"), "Expected conditional import of bindDialog:\n{}", res);
}

#[test]
fn test_embedded_dialog_aria_props_and_multi_instance_isolation() {
    let content = r#"
    <Dialog triggerLabel="Delete Item" title="Confirm Delete">
        <p>Are you sure?</p>
    </Dialog>
    <Dialog id="settings-dlg" triggerLabel="Settings" title="Preferences">
        <p>Theme settings</p>
    </Dialog>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();

    // Wrapper uses __erm_raw_props and scopes useState per anchorId instance
    assert!(
        res.contains("async function Dialog(anchorId, __erm_raw_props)"),
        "Expected __erm_raw_props wrapper parameter:\n{}",
        res
    );
    assert!(
        res.contains("const useState = (v, n) => erm.init(v, n ? (anchorId + \":\" + n) : anchorId);"),
        "Expected per-instance anchorId scoping for component useState:\n{}",
        res
    );
    assert!(res.contains("role=\"dialog\""));
    assert!(res.contains("aria-modal=\"true\""));
    assert!(res.contains("aria-haspopup=\"dialog\""));
    assert!(res.contains("aria-expanded=\"false\""));
    assert!(res.contains("id=\"settings-dlg-trigger\""));
    assert!(res.contains("id=\"settings-dlg-panel\""));
    assert!(res.contains("aria-labelledby=\"settings-dlg-title\""));
    assert!(res.contains("Confirm Delete"));
    assert!(res.contains("Are you sure?"));
    assert!(res.contains("Preferences"));
    assert!(res.contains("import { bindDialog } from '/modules/erm/a11y.js';"));

    // Multi-instance data-erm-bind-id must be scoped per anchor instance rather than colliding
    let bind_id_prefix = "data-erm-bind-id=\"erm-anchor-dialog-";
    let scoped_count = res.matches(bind_id_prefix).count();
    assert!(
        scoped_count >= 4,
        "Expected scoped data-erm-bind-id for both Dialog instances (got {}):\n{}",
        scoped_count,
        res
    );
    assert!(
        !res.contains("data-erm-bind-id=\"erm-attr-"),
        "Unscoped data-erm-bind-id must not appear across Dialog instances:\n{}",
        res
    );
}

#[test]
fn test_embedded_interactive_aria_widgets_compile_with_roles() {
    let content = r#"
    <Popover triggerLabel="Info">Details</Popover>
    <Menu triggerLabel="Actions">
        <button type="button" role="menuitem">Edit</button>
        <button type="button" role="menuitem">Delete</button>
    </Menu>
    <Accordion title="First">Body one</Accordion>
    <Tabs defaultValue="overview">
        <div role="tablist">
            <button type="button" role="tab" data-value="overview">Overview</button>
            <button type="button" role="tab" data-value="api">API</button>
        </div>
        <div role="tabpanel">Tab 1</div>
        <div role="tabpanel">Tab 2</div>
    </Tabs>
    <Select label="Role" value="Admin">
        <button type="button" role="option" data-value="Admin">Admin</button>
        <button type="button" role="option" data-value="Editor">Editor</button>
    </Select>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();

    assert!(res.contains("aria-haspopup=\"menu\""), "Missing Menu ARIA:\n{}", res);
    assert!(res.contains("role=\"menu\""), "Missing role=menu:\n{}", res);
    assert!(res.contains("role=\"tablist\""), "Missing role=tablist:\n{}", res);
    assert!(res.contains("role=\"tab\""), "Missing role=tab:\n{}", res);
    assert!(res.contains("role=\"tabpanel\""), "Missing role=tabpanel:\n{}", res);
    assert!(res.contains("aria-haspopup=\"listbox\""), "Missing Select ARIA:\n{}", res);
    assert!(res.contains("role=\"listbox\""), "Missing role=listbox:\n{}", res);
    assert!(res.contains("from '/modules/erm/a11y.js'"), "Missing modular a11y import:\n{}", res);
    for binder in ["bindPopover", "bindMenu", "bindAccordion", "bindTabs", "bindSelect"] {
        assert!(res.contains(binder), "Missing {} in output:\n{}", binder, res);
    }
    assert!(!res.contains("< data-erm-line"), "Multi-line tags must not mangle tag name:\n{}", res);
    assert!(res.contains("isOpen: () => {\n    return erm.get(open);\n}"), "Menu/Popover/Select must transpile state getters:\n{}", res);
    assert!(res.contains("activeValue: () => {\n    return erm.get(active);\n}"), "Tabs must transpile activeValue getter:\n{}", res);
    assert!(res.contains("value: () => {\n    return erm.get(selected);\n}"), "Select must transpile selected value getter:\n{}", res);
}

#[test]
fn test_embedded_static_eds_components_elide_to_zero_js() {
    let content = r#"
    <script>
    import Card from '@eds/Card.erm';
    import Text from '@eds/Text.erm';
    import Badge from '@eds/Badge.erm';
    import Button from '@eds/Button.erm';
    import Stack from '@eds/Stack.erm';
    </script>

    <Stack>
        <Card class="highlight">
            <Text>Hello Static</Text>
            <Badge>New</Badge>
            <Button>Continue</Button>
        </Card>
    </Stack>
    "#;
    let params = std::collections::HashMap::new();
    let res = process_erm_component(".", content, false, &params).unwrap();

    assert!(!res.contains("__erm_script"), "Static @eds components should emit zero runtime script:\n{}", res);
    assert!(!res.contains("/modules/erm/runtime.js"), "Static @eds components should not import runtime.js:\n{}", res);
    assert!(res.contains("Hello Static"));
    assert!(res.contains("New"));
    assert!(res.contains("Continue"));
    assert!(res.contains("erm-card-data-e-"), "Expected inlined useStyle classes:\n{}", res);

    let prod_res = process_erm_component(".", content, true, &params).unwrap();
    assert!(!prod_res.contains("<script"), "Production static page must emit zero <script> tags:\n{}", prod_res);
}

#[test]
fn test_user_component_directory_overrides_embedded_dialog() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let temp_dir = std::env::temp_dir().join(format!("erm_dialog_override_{}", unique));
    std::fs::create_dir_all(temp_dir.join("pages")).unwrap();
    std::fs::create_dir_all(temp_dir.join("components")).unwrap();

    std::fs::write(
        temp_dir.join("components/Dialog.erm"),
        "<div class=\"user-custom-dialog\"><slot /></div>",
    )
    .unwrap();

    let page_erm = "<Dialog>Custom Body</Dialog>";
    let page_path = temp_dir.join("pages/index.erm");
    std::fs::write(&page_path, page_erm).unwrap();

    let params = std::collections::HashMap::new();
    let res = process_erm_component(page_path.to_str().unwrap(), page_erm, true, &params).unwrap();

    assert!(res.contains("user-custom-dialog"), "Expected user Dialog.erm override:\n{}", res);
    assert!(res.contains("Custom Body"));
    assert!(!res.contains("bindDialog"), "Overridden static Dialog should not use embedded Dialog:\n{}", res);

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_all_embedded_eds_components_compile_and_a11y_js_minifies_cleanly() {
    // 1. Every embedded static .erm component in @eds/ must compile cleanly with zero runtime script
    let static_names = ["Box", "Text", "Title", "Code", "Badge", "Button", "Card", "Stack", "Group", "Center"];
    let mut imports = String::from("<script>\n");
    let mut body = String::new();
    for name in &static_names {
        imports.push_str(&format!("import {} from '@eds/{}.erm';\n", name, name));
        if matches!(*name, "Box" | "Stack" | "Group" | "Center" | "Card") {
            body.push_str(&format!("<{}><span>{} content</span></{}>\n", name, name, name));
        } else {
            body.push_str(&format!("<{}>{} label</{}>\n", name, name, name));
        }
    }
    imports.push_str("</script>\n");
    let full_static = format!("{}{}", imports, body);
    let params = std::collections::HashMap::new();
    let compiled_static = process_erm_component(".", &full_static, true, &params).unwrap();
    assert!(
        !compiled_static.contains("<script"),
        "All static @eds components in production mode must emit zero <script>:\n{}",
        compiled_static
    );
    for name in &static_names {
        assert!(compiled_static.contains(name), "Missing rendered output for {}", name);
    }

    // 2. Minified runtime.js & a11y.js must remain non-empty and free of stray development HMR imports after rewrite
    let runtime_src = include_str!("../../init/modules/erm/runtime.js");
    let a11y_src = include_str!("../../init/modules/erm/a11y.js");
    let min_runtime = super::minify::minify_js(runtime_src);
    let min_a11y = super::minify::minify_js(a11y_src);
    assert!(min_runtime.contains("resolveDomTarget"), "Minified runtime missing resolveDomTarget");
    assert!(min_a11y.contains("bindDialog") && min_a11y.contains("bindSelect") && min_a11y.contains("announce"));

    // 3. Syntax-check minified JS with node if available on host
    if let Ok(status) = std::process::Command::new("node").arg("--version").output() {
        if status.status.success() {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let tmp = std::env::temp_dir().join(format!("eronom_js_min_{}", unique));
            std::fs::create_dir_all(&tmp).unwrap();
            let rt_file = tmp.join("runtime.mjs");
            let a11y_file = tmp.join("a11y.mjs");
            std::fs::write(&rt_file, &min_runtime).unwrap();
            std::fs::write(&a11y_file, &min_a11y).unwrap();
            let c1 = std::process::Command::new("node").arg("--check").arg(&rt_file).status().unwrap();
            let c2 = std::process::Command::new("node").arg("--check").arg(&a11y_file).status().unwrap();
            let _ = std::fs::remove_dir_all(&tmp);
            assert!(c1.success(), "Minified runtime.js failed node --check");
            assert!(c2.success(), "Minified a11y.js failed node --check");
        }
    }
}

#[test]
fn test_component_spread_props_static_elision_and_class_merge() {
    let content = r#"
    <script>
        import Card from '@eds/Card.erm';
        import Button from '@eds/Button.erm';
    </script>
    <Card id="hero-card" class="highlight" data-testid="card-1" aria-label="Profile card">
        <Button type="submit" disabled class="cta" aria-busy="true">Save</Button>
    </Card>
    "#;
    let params = std::collections::HashMap::new();
    let html = process_erm_component(".", content, true, &params).unwrap();

    assert!(!html.contains("<script"), "Static spread components must emit zero JS:\n{}", html);
    assert!(!html.contains("data-erm-bind-id"), "Elided static spread must strip data-erm-bind-id:\n{}", html);
    assert!(!html.contains("erm-attr-"), "Elided static spread must not leak erm-attr IDs:\n{}", html);
    assert!(!html.contains("{..."), "Raw spread token must not remain in HTML:\n{}", html);

    assert!(html.contains("id=\"hero-card\""), "Expected forwarded id:\n{}", html);
    assert!(html.contains("data-testid=\"card-1\""), "Expected forwarded data-testid:\n{}", html);
    assert!(html.contains("aria-label=\"Profile card\""), "Expected forwarded aria-label:\n{}", html);
    assert!(
        html.contains("erm-card-data-e-") && html.contains("highlight\""),
        "Expected merged Card class + highlight:\n{}",
        html
    );
    assert!(
        html.contains("type=\"submit\"") && !html.contains("type=\"button\""),
        "Expected spread type=\"submit\" to override Button default:\n{}",
        html
    );
    assert!(html.contains(" disabled"), "Expected bare boolean disabled attribute:\n{}", html);
    assert!(
        html.contains("erm-btn-data-e-") && html.contains("cta\""),
        "Expected merged Button class + cta:\n{}",
        html
    );
}

#[test]
fn test_component_spread_props_dynamic_reactivity_and_reverse_order() {
    let content = r#"
    <script>
        import Card from '@eds/Card.erm';
        let active = useState(false);
        let count = useState(0);
    </script>
    <!-- Comment mentioning {...props} must stay untouched -->
    <Card id="dyn-card" class={active ? 'is-active' : 'is-idle'} data-count={count} on:click={() => active = !active}>
        <span>Body</span>
    </Card>
    export function ReverseBox(props) {
        <div {...props} class="box-base"><slot /></div>
    }
    <ReverseBox id="rev-1" class="accent" />
    "#;
    let params = std::collections::HashMap::new();
    let html = process_erm_component(".", content, false, &params).unwrap();

    assert!(html.contains("bindSpread("), "Dynamic spread must emit bindSpread:\n{}", html);
    assert!(
        html.contains("erm-card-data-e-"),
        "Dynamic Card bindSpread should preserve base CSS class:\n{}",
        html
    );
    assert!(html.contains("\"data-count\": () => (erm.get(count))"), "Reactive caller prop must be transpiled and hyphenated key quoted:\n{}", html);
    assert!(html.contains("erm.set(active, (!erm.get(active)))") || html.contains("erm.set(active, !erm.get(active))"), "Event handler prop must transpile state writes:\n{}", html);
    assert!(html.contains("id=\"dyn-card\""), "Static id alongside dynamic props must still SSR:\n{}", html);
    assert!(html.contains("class=\"box-base accent\"") && html.contains("id=\"rev-1\""), "Reverse spread order must merge class cleanly:\n{}", html);

    let body_section = html.split("<body>").nth(1).unwrap().split("<script").next().unwrap();
    assert!(body_section.contains("<!-- Comment mentioning {...props} must stay untouched -->"), "HTML comment must remain untouched without injected data-erm-bind-id/data-e-:\n{}", body_section);
    assert!(!html.contains("el.innerHTML = `\n<div data-erm-line=\"17\" class=\"erm-card-data-e-85a0f7d9d78d9519\" data-erm-bind-id=\"${anchorId}erm-attr-76\" {...props}"), "fallback_html must strip raw spread token:\n{}", html);
}

#[test]
fn test_compile_erm_to_er_builder_static_elision_and_pure_return() {
    let content = r#"
    <script>
        import Card from '@eds/Card.erm';
        import Text from '@eds/Text.erm';
    </script>
    <Card>
        <Text>Static Cranelift Shell</Text>
    </Card>
    "#;
    let lowered = super::lower_er::compile_erm_to_er_builder(
        "index.erm",
        content,
        "render_page_index",
        true,
        true,
    )
    .expect("compile_erm_to_er_builder failed");

    assert!(lowered.is_pure_static, "Expected static EDS page to fold cleanly");
    assert!(!lowered.uses_client_runtime, "Expected zero client JS on pure static page");
    assert!(
        lowered.er_source.contains("export fn render_page_index(c)"),
        "Missing builder function:\n{}",
        lowered.er_source
    );
    assert!(
        lowered.er_source.contains("Static Cranelift Shell")
            && !lowered.er_source.contains("arrayPush(__erm_buf"),
        "Static page should emit direct return literal without buffer pushes:\n{}",
        lowered.er_source
    );
    assert!(
        !lowered.er_source.contains("<script"),
        "Pure static lowered output must not emit client <script> tags:\n{}",
        lowered.er_source
    );

    let tokens = crate::frontend::lexer::lex(&lowered.er_source);
    let mut parser = crate::frontend::Parser::new(tokens);
    let stmts = parser.parse().expect("Lowered static .er output must parse cleanly");
    assert!(!stmts.is_empty());
}

fn eval_er_test_string_array(check_script: &str, tag: &str) -> Vec<String> {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let temp_dir = std::env::temp_dir().join(format!("eronom_lower_er_{}_{}", tag, unique));
    std::fs::create_dir_all(&temp_dir).unwrap();

    let mut vm = crate::vm::execute::VM::new();
    vm.register_global(
        "arrayLen",
        crate::vm::value::Value::native_function(crate::vm::er_http::native_array_len),
    );
    vm.register_global(
        "arrayPush",
        crate::vm::value::Value::native_function(crate::vm::er_http::native_array_push),
    );
    crate::vm::er_http::register_eronom_file_api(&mut vm).unwrap();

    let check_file = temp_dir.join("check.er");
    std::fs::write(&check_file, check_script).unwrap();
    let stmts = crate::frontend::parse_and_resolve_imports(&check_file)
        .expect("Lowered .er module + driver must parse cleanly");
    let func = crate::vm::compiler::Compiler::new()
        .compile(&stmts)
        .expect("Lowered .er module must compile cleanly");
    let ptr = crate::vm::gc::gc_allocate(crate::vm::gc::GcData::Function(Box::new(func)));
    vm.run_function_ptr(ptr).expect("VM run failed");

    let res_val = *vm
        .get_global("__test_result")
        .expect("__test_result global missing");
    assert!(res_val.is_array());
    let out = unsafe {
        if let crate::vm::gc::GcData::Array(ref arr) = (*res_val.as_gc_ptr()).data {
            arr.iter()
                .map(|v| v.as_str().unwrap_or("").to_string())
                .collect::<Vec<_>>()
        } else {
            panic!("Expected array result");
        }
    };

    let _ = std::fs::remove_dir_all(&temp_dir);
    out
}

#[test]
fn test_compile_erm_to_er_builder_dynamic_if_for_escape_and_execution() {
    let content = r#"
    <script server>
        let role = c.req.query.role
        let filter = c.req.query.q
        let items = c.req.params.items
    </script>
    <script>
        const clicks = useState(2)
    </script>
    <style>
        .hero { color: #2563eb; }
    </style>

    <main class="hero">
        <h1>Role: {role}</h1>
        <button onClick={() => clicks++}>Clicks: {clicks}</button>
        @if filter === "vip" {
            <p class="vip">VIP View</p>
        } @elseif filter === "basic" {
            <p class="basic">Basic View</p>
        } @else {
            <p class="all">All View</p>
        }
        <ul>
            @for item, idx in items {
                <li>{idx}: {item}</li>
            } @empty {
                <li class="empty">Empty Items</li>
            }
        </ul>
    </main>
    "#;

    let lowered = super::lower_er::compile_erm_to_er_builder(
        "dashboard.erm",
        content,
        "render_page_dashboard",
        false,
        true,
    )
    .expect("compile_erm_to_er_builder failed");

    assert!(!lowered.is_pure_static);
    assert!(lowered.uses_client_runtime);
    assert!(lowered.er_source.contains("if (filter == \"vip\")"));
    assert!(lowered.er_source.contains("else if (filter == \"basic\")"));
    assert!(lowered.er_source.contains("for (item in __erm_list_0)"));
    assert!(lowered.er_source.contains("__erm_escape_html(role)"));
    assert!(lowered.er_source.contains("__erm_escape_html(clicks)"));

    let check_script = format!(
        r#"{}
let out1 = render_page_dashboard({{
  req: {{
    query: {{ role: "<script>admin</script>", q: "vip" }},
    params: {{ items: ["First", "Second"] }}
  }}
}})
let out2 = render_page_dashboard({{
  req: {{
    query: {{ role: "guest", q: "other" }},
    params: {{ items: [] }}
  }}
}})
export let __test_result = [out1, out2]
"#,
        lowered.er_source
    );
    let results = eval_er_test_string_array(&check_script, "ssr");
    let out1 = &results[0];
    let out2 = &results[1];

    assert!(
        out1.contains("Role: &lt;script&gt;admin&lt;/script&gt;"),
        "Expected XSS-escaped role in out1:\n{}",
        out1
    );
    assert!(
        out1.contains("class=\"vip\">VIP View</p>"),
        "Expected VIP branch in out1:\n{}",
        out1
    );
    assert!(
        out1.contains(">0: First</li>") && out1.contains(">1: Second</li>"),
        "Expected @for indexed items in out1:\n{}",
        out1
    );
    assert!(
        out1.contains(">2</span>"),
        "Expected server initial count=2 inside hydrated span:\n{}",
        out1
    );
    assert!(
        out1.contains(".hero"),
        "Expected scoped <style> block preserved:\n{}",
        out1
    );

    assert!(out2.contains("Role: guest"), "Expected guest in out2:\n{}", out2);
    assert!(
        out2.contains("class=\"all\">All View</p>"),
        "Expected @else branch in out2:\n{}",
        out2
    );
    assert!(
        out2.contains("class=\"empty\">Empty Items</li>"),
        "Expected @empty branch in out2:\n{}",
        out2
    );
}

#[test]
fn test_compile_erm_to_ppr_page_splits_dynamic_holes_and_folds_static() {
    let static_loading_src = r#"
    <header>Static Header</header>
    <Loading fallback={<div class="skeleton">Loading static...</div>}>
        <div class="ready">Evaluated At Build Time</div>
    </Loading>
    "#;
    let ppr_static = compile_erm_to_ppr_page(
        "app/pages/about.erm",
        static_loading_src,
        "render_page_about",
        true,
        false,
    )
    .expect("compile pure static <Loading> PPR page");
    assert!(ppr_static.is_pure_static);
    assert!(!ppr_static.requires_full_ssr);
    assert!(ppr_static.holes.is_empty());
    let static_shell = ppr_static.shell_html.expect("static shell");
    assert!(static_shell.contains("Evaluated At Build Time"));
    assert!(!static_shell.contains("data-erm-hole"));
    assert!(!static_shell.contains("Loading static..."));

    let dynamic_ppr_src = r#"
    <script server>
        let user = c.req.query.user;
        let items = ["One", "Two"];
    </script>
    <header>Static Shell Banner</header>
    <Loading fallback={<div class="skeleton">Loading dynamic...</div>}>
        <section>
            <h3>User: {user}</h3>
            <ul>@for item in items {<li>{item}</li>}</ul>
        </section>
    </Loading>
    <Loading fallback={<span>Static 2 fallback</span>}>
        <p>Static Panel</p>
    </Loading>
    "#;
    let ppr_dyn = compile_erm_to_ppr_page(
        "app/pages/index.erm",
        dynamic_ppr_src,
        "render_page_index",
        true,
        true,
    )
    .expect("compile mixed static + dynamic <Loading> PPR page");
    assert!(!ppr_dyn.is_pure_static);
    assert!(!ppr_dyn.requires_full_ssr);
    assert_eq!(ppr_dyn.holes.len(), 1);
    assert_eq!(ppr_dyn.holes[0].hole_id, "0");
    assert_eq!(ppr_dyn.holes[0].fn_name, "render_page_index_hole_0");

    let shell = ppr_dyn.shell_html.expect("dynamic PPR static shell");
    assert!(shell.contains("Static Shell Banner"));
    assert!(shell.contains("data-erm-hole=\"0\""));
    assert!(shell.contains("Loading dynamic..."));
    assert!(shell.contains("Static Panel"));
    assert!(!shell.contains("Static 2 fallback"));
    assert!(!shell.contains("render_page_index_hole_0"));

    let er_src = ppr_dyn.er_source.expect("dynamic hole .er builder");
    assert!(er_src.contains("export fn render_page_index_hole_0(c)"));
    assert!(er_src.contains("export fn __erm_ppr_chunk(id, frag)"));

    let full_probe = format!(
        "{}\nlet chunk_out = __erm_ppr_chunk(\"0\", render_page_index_hole_0({{ req: {{ query: {{ user: \"<A&B>\" }} }} }}))\nexport let __test_result = [chunk_out]\n",
        er_src
    );
    let results = eval_er_test_string_array(&full_probe, "ppr");
    let out_str = &results[0];
    assert!(out_str.contains("<template data-erm-hole-content=\"0\">"), "{}", out_str);
    assert!(out_str.contains("User: &lt;A&amp;B&gt;"), "{}", out_str);
    assert!(out_str.contains(">One</li>"), "{}", out_str);
    assert!(out_str.contains(">Two</li>"), "{}", out_str);
    assert!(out_str.contains("h.replaceWith(t.content)"), "{}", out_str);
}

#[test]
fn test_prune_unused_eds_css_and_prod_output_treeshakes_css() {
    let raw_eds = r#"/* === Eronom Design System (EDS): LLM-Safe Tokens & Utility Style Props === */
:root {
  color-scheme: light dark;
  --eds-bg-card: light-dark(#fff, #111);
  --eds-bg-danger: light-dark(#e00, #f44);
  --eds-space-md: 0.75rem;
  --eds-space-3xl: 3rem;
}
.eds-card { background-color: var(--eds-bg-card); padding: var(--eds-space-md); }
.eds-btn-danger { background-color: var(--eds-bg-danger); }
.eds-badge { display: inline-flex; }
.eds-badge-success { color: green; }
.eds-p-3xl { padding: var(--eds-space-3xl); }
[hidden] { display: none !important; }
"#;
    let ctx = r#"<div class="eds-card" data-kind="eds-badge-${status}"></div>"#;
    let pruned = super::page::prune_unused_eds_css(raw_eds, ctx);

    assert!(pruned.contains(".eds-card {"));
    assert!(pruned.contains(".eds-badge-success {"));
    assert!(pruned.contains("[hidden] {"));
    assert!(pruned.contains("--eds-bg-card:"));
    assert!(pruned.contains("--eds-space-md:"));
    assert!(!pruned.contains(".eds-btn-danger"), "Unused rule should be pruned:\n{}", pruned);
    assert!(!pruned.contains(".eds-p-3xl"), "Unused rule should be pruned:\n{}", pruned);
    assert!(!pruned.contains("--eds-bg-danger"), "Unused root variable should be pruned:\n{}", pruned);
    assert!(!pruned.contains("--eds-space-3xl"), "Unused root variable should be pruned:\n{}", pruned);

    let erm_page = r#"<Box p="md" bg="card"><Text>Hello Tree Shake</Text></Box>"#;
    let params = std::collections::HashMap::new();
    let prod_html = process_erm_component(".", erm_page, true, &params).unwrap();
    assert!(prod_html.contains(".eds-p-md{"));
    assert!(prod_html.contains(".eds-bg-card{"));
    assert!(!prod_html.contains(".eds-p-3xl{"), "Unused EDS utility should not ship in prod:\n{}", prod_html);
}

#[test]
fn test_indexeddb_js_minifies_and_conditional_auto_imports() {
    let idb_src = include_str!("../../init/modules/erm/indexeddb.js");
    let min_idb = super::minify::minify_js(idb_src);
    assert!(min_idb.len() > 2000 && !min_idb.contains("// Eronom"));
    assert!(min_idb.contains("export function openDB("));
    assert!(min_idb.contains("export function useIndexedDB("));
    assert!(min_idb.contains("export function useIndexedDBQuery("));
    assert!(min_idb.contains("export function createIndexedDBStore("));
    assert!(min_idb.contains("export const keyRange="));

    let params = std::collections::HashMap::new();

    // Pages without IndexedDB (even containing "sidebar") must not auto-import indexeddb.js
    let non_idb_page = r#"
    <script>
        const sidebar = useState(true);
    </script>
    <div class="sidebar">{sidebar}</div>
    "#;
    let non_idb_html = process_erm_component(".", non_idb_page, false, &params).unwrap();
    assert!(
        !non_idb_html.contains("/modules/erm/indexeddb.js"),
        "Pages without IndexedDB APIs must not import indexeddb.js:\n{}",
        non_idb_html
    );

    // Pages using useIndexedDB, openDB, keyRange, or explicit import auto-import only used exports
    let idb_page = r#"
    <script>
        import { openDB, keyRange } from 'erm/indexeddb';
        const notes = useIndexedDB("app-db", "notes", "drafts", ["initial"]);
        async function loadFiltered() {
            const db = await openDB("app-db", 1, {});
            return await db.getAll("notes", keyRange.lowerBound("a"));
        }
    </script>
    <p>{notes}</p>
    <button onClick={loadFiltered}>Load</button>
    "#;
    let idb_html = process_erm_component(".", idb_page, false, &params).unwrap();
    assert!(
        idb_html.contains("from '/modules/erm/indexeddb.js'"),
        "Expected auto-import from /modules/erm/indexeddb.js:\n{}",
        idb_html
    );
    assert!(idb_html.contains("useIndexedDB"), "Missing useIndexedDB import:\n{}", idb_html);
    assert!(idb_html.contains("openDB"), "Missing openDB import:\n{}", idb_html);
    assert!(idb_html.contains("keyRange"), "Missing keyRange import:\n{}", idb_html);
    assert!(
        !idb_html.contains("erm.get(openDB)"),
        "Explicit client module import must not rewrite openDB as a reactive state var:\n{}",
        idb_html
    );
    assert!(
        !idb_html.contains("await useIndexedDB("),
        "useIndexedDB must not be rewritten with await:\n{}",
        idb_html
    );
    assert!(
        idb_html.contains("[\"initial\"]") || idb_html.contains("[ \"initial\" ]"),
        "Expected SSR initial defaultValue pre-population:\n{}",
        idb_html
    );
}

#[test]
fn test_indexeddb_bare_hook_and_ssr_ppr_lowering() {
    let bad_markup = "<p>useIndexedDB(\"db\", \"store\", \"k\", 0)</p>";
    let params = std::collections::HashMap::new();
    assert!(
        process_erm_component(".", bad_markup, false, &params).is_err(),
        "Bare useIndexedDB call in markup should be rejected"
    );

    let ssr_src = r#"
    <script>
        const theme = useIndexedDB("app", "prefs", "theme", "light");
        const [items, itemsMeta] = useIndexedDBQuery("app", "todos", { initialValue: ["T1"] });
        async function saveAll() {
            const db = await openDB("app", 1, {});
            await db.put("prefs", "dark", "theme");
        }
    </script>
    <main>
        <span>{theme}</span>
        <ul>@for item in items {<li>{item}</li>}</ul>
        <button onClick={saveAll}>Save</button>
    </main>
    "#;
    let lowered = super::lower_er::compile_erm_to_er_builder(
        ".",
        ssr_src,
        "render_page_idb",
        false,
        true,
    )
    .unwrap();
    assert!(!lowered.is_pure_static);
    assert!(lowered.uses_client_runtime);
    let (server_prelude, _) = lowered
        .er_source
        .split_once("let __erm_buf = []")
        .expect("lowered .er builder should contain __erm_buf");
    assert!(
        !server_prelude.contains("openDB(")
            && !server_prelude.contains("useIndexedDB(")
            && !server_prelude.contains("useIndexedDBQuery("),
        "Lowered server prelude must exclude client IndexedDB calls:\n{}",
        server_prelude
    );
    assert!(
        server_prelude.contains("let theme = \"light\""),
        "Lowered server prelude must preserve useIndexedDB SSR default:\n{}",
        server_prelude
    );
    assert!(
        server_prelude.contains("let items = [\"T1\"]"),
        "Lowered server prelude must preserve useIndexedDBQuery initialValue:\n{}",
        server_prelude
    );
    assert!(
        lowered.er_source.contains("/modules/erm/indexeddb.js"),
        "Lowered client HTML wrapper must retain /modules/erm/indexeddb.js import:\n{}",
        lowered.er_source
    );

    let ppr_src = r#"
    <script>
        const count = useIndexedDB("app", "prefs", "count", 7);
    </script>
    <header>Static Banner</header>
    <Loading fallback={<p>Loading...</p>}>
        <span>Count: {count}</span>
    </Loading>
    "#;
    let ppr = compile_erm_to_ppr_page(".", ppr_src, "render_ppr_idb", false, true).unwrap();
    assert!(ppr.uses_client_runtime);
    let shell = ppr.shell_html.expect("PPR shell html");
    assert!(shell.contains("/modules/erm/indexeddb.js"), "PPR shell should retain indexeddb import:\n{}", shell);
}

#[test]
fn test_child_component_with_indexeddb_not_elided() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp = std::env::temp_dir().join(format!("eronom_idb_comp_{}", unique));
    std::fs::create_dir_all(tmp.join("components")).unwrap();

    std::fs::write(
        tmp.join("components/DraftBox.erm"),
        r#"
        <script>
            const draft = useIndexedDB("app-db", "drafts", "hero", "Hello Draft");
        </script>
        <div class="draft-box">{draft}</div>
        "#,
    )
    .unwrap();
    let page_src = r#"
    <script>
        import DraftBox from './components/DraftBox.erm';
    </script>
    <section>
        <DraftBox />
    </section>
    "#;
    let page_file = tmp.join("index.erm");
    std::fs::write(&page_file, page_src).unwrap();

    let params = std::collections::HashMap::new();
    let html = process_erm_component(page_file.to_str().unwrap(), page_src, false, &params).unwrap();
    assert!(
        html.contains("/modules/erm/indexeddb.js"),
        "Child component using useIndexedDB must prevent static elision and propagate module import:\n{}",
        html
    );
    assert!(html.contains("useIndexedDB"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_slotted_component_preserves_for_and_if_anchor_ids() {
    let page_src = r#"
    <script>
        import Stack from '@eds/Stack.erm';
        import Card from '@eds/Card.erm';
        let items = useState(["one"]);
        let showExtra = useState(true);
    </script>
    <Stack>
        <Card>
            <ul>
                @for item in items {
                    <li>{item}</li>
                } @empty {
                    <li>empty</li>
                }
            </ul>
            @if (showExtra) {
                <p>Shown</p>
            } @else {
                <p>Hidden</p>
            }
        </Card>
    </Stack>
    "#;
    let params = std::collections::HashMap::new();
    let html = process_erm_component(".", page_src, false, &params).unwrap();
    assert!(
        html.contains("id=\"erm-for-0\"") && html.contains("renderFor(\"erm-for-0\""),
        "Slotted @for HTML anchor id and renderFor target must match:\n{}",
        html
    );
    assert!(
        html.contains("id=\"erm-if-0\"") && html.contains("renderIf(\"erm-if-0\""),
        "Slotted @if HTML anchor id and renderIf target must match:\n{}",
        html
    );
    assert!(
        !html.contains("-erm-for-0") && !html.contains("-erm-if-0"),
        "Slotted outer block anchors must not receive mismatched slot prefixes:\n{}",
        html
    );
}

#[test]
fn test_ssr_and_ppr_lower_client_reactive_for_and_if_hydration() {
    let page_src = r#"
    <script>
        import Stack from '@eds/Stack.erm';
        import Card from '@eds/Card.erm';
        let visible = useState(true);
        let notes = useIndexedDB("test-db", "kv", "notes", ["First note"]);
    </script>
    <Stack>
        <Card>
            @if (visible) {
                <p>Visible banner</p>
            } @else {
                <p>Hidden banner</p>
            }
            <ul>
                @for note, idx in notes {
                    <li>#{idx + 1}: {note}</li>
                } @empty {
                    <li>No notes</li>
                }
            </ul>
        </Card>
    </Stack>
    "#;

    let lowered = super::lower_er::compile_erm_to_er_builder(
        "notes.erm",
        page_src,
        "render_page_notes",
        false,
        true,
    )
    .expect("SSR lowering failed");

    assert!(
        lowered.er_source.contains("id=\\\"erm-if-0\\\"")
            && lowered.er_source.contains("renderIf(\\\"erm-if-0\\\"")
            && lowered.er_source.contains("renderFor(\\\"erm-for-0\\\"")
            && lowered.er_source.contains("id=\\\"erm-for-0\\\""),
        "SSR lowered output must include matching erm-if-0/erm-for-0 DOM spans and client renderIf/renderFor:\n{}",
        lowered.er_source
    );

    let ppr = super::lower_er::compile_erm_to_ppr_page(
        "notes.erm",
        page_src,
        "render_page_notes",
        true,
        true,
    )
    .expect("PPR lowering failed");
    assert!(ppr.requires_full_ssr);
    let ppr_er = ppr.er_source.expect("PPR er_source");
    assert!(
        ppr_er.contains("renderFor(\\\"erm-for-0\\\"")
            && ppr_er.contains("id=\\\"erm-for-0\\\"")
            && ppr_er.contains("renderIf(\\\"erm-if-0\\\"")
            && ppr_er.contains("id=\\\"erm-if-0\\\""),
        "PPR lowered output must include matching erm-if-0/erm-for-0 DOM spans and client renderIf/renderFor:\n{}",
        ppr_er
    );

    let check_script = format!(
        "{}\nexport let __test_result = [render_page_notes({{}})]\n",
        lowered.er_source
    );
    let res = eval_er_test_string_array(&check_script, "idb_ssr_hydrate");
    let rendered = &res[0];
    assert!(
        rendered.contains("<span id=\"erm-for-0\" style=\"display:contents;\">")
            && rendered.contains("#1: First note")
            && rendered.contains("<span id=\"erm-if-0\" style=\"display:contents;\">")
            && rendered.contains("Visible banner"),
        "Executed SSR builder must render hydrated spans around SSR content:\n{}",
        rendered
    );
}

#[test]
fn test_minified_runtime_spa_router_rewrites_zero_whitespace_imports() {
    let runtime_src = include_str!("../../init/modules/erm/runtime.js");
    let stripped = super::minify::strip_hmr_for_prod(runtime_src);
    let minified = super::minify::minify_js(&stripped);
    assert!(
        minified.contains(r#"/\bfrom\s*(['"])(\/[^'"]+)\1/g"#),
        "Minified runtime must preserve zero-whitespace `from'/assets/...'` SPA import rewriting"
    );
    assert!(
        minified.contains(r#"/\bimport\s*(['"])(\/[^'"]+)\1/g"#),
        "Minified runtime must preserve zero-whitespace `import'/assets/...'` SPA import rewriting"
    );
    assert!(
        minified.contains("delete el.__erm_rendered"),
        "SPA navigate() must clear cached directive render markers on reconciled anchors"
    );
}






