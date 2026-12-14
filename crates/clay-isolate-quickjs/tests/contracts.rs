use clay_core::{
    sync_effect_handler, Base, CapabilityGrant, CapabilityId, ContractSuite, ContractTest,
    EffectName, EffectSpec, EffectTable, Module, ModuleId, Overlay, OverlayManifest,
    ResourceLimits, RollbackClass, Runtime, Slot, Version,
};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

fn id(name: &str) -> ModuleId {
    ModuleId::new(name).unwrap()
}
fn slot(name: &str, major: u64) -> Slot {
    Slot::new(
        id(name),
        Module::js(id(name), "export default x => x"),
        json!({}),
        json!({}),
        vec![],
        5,
    )
    .unwrap()
    .with_contract_version(Version::new(major, 0, 0))
}

fn plugin() -> Overlay {
    let manifest: OverlayManifest = serde_json::from_value(json!({
        "name":"user/title", "version":"0.2.0", "extends":"title",
        "input_schema":{}, "output_schema":{},
        "compatibility":{"product":"notes","slots":{"title":"^1.0.0"}}
    }))
    .unwrap();
    Overlay::new(
        manifest,
        vec![Module::js(
            id("title"),
            "import prev from 'clay:prev'; export default async x => prev(x)",
        )],
    )
}

async fn host(product: &str, title: u64, other: u64) -> Runtime {
    let base = Base::new_named(
        product,
        Version::new(4, other, 0),
        vec![slot("title", title), slot("other", other)],
    )
    .unwrap();
    Runtime::new(
        base,
        Arc::new(QuickJsIsolate::new()),
        EffectTable::new(5),
        ResourceLimits::default(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn independent_versions_and_product_identity_are_checked() {
    for other in [1, 2] {
        let host = host("notes", 1, other).await;
        host.activate(host.submit(plugin()).await.into_admitted().unwrap())
            .await
            .unwrap();
        let snapshot = host.inspect();
        assert_eq!(
            snapshot.slots[&id("title")].contract_version,
            Some(Version::new(1, 0, 0))
        );
        assert_eq!(
            snapshot.active_overlays[0].package_digest,
            plugin().package_digest()
        );
    }
    let changed = host("notes", 2, 1).await;
    assert!(!changed.submit(plugin()).await.is_admitted());
    let first = host("notes", 1, 1).await;
    let wrong = host("other", 1, 1).await;
    assert!(!wrong.submit(plugin()).await.is_admitted());
    // Product identity is independent of the slot content digest.
    let token = first.submit(plugin()).await.into_admitted().unwrap();
    assert!(wrong.activate(token).await.is_err());
    let mut multi = plugin();
    multi
        .manifest
        .compatibility
        .as_mut()
        .unwrap()
        .slots
        .insert(id("other"), "^2".parse().unwrap());
    assert!(!first.submit(multi).await.is_admitted());
    let mut different_schema = plugin();
    different_schema.manifest.input_schema = json!({"type":"string"});
    assert!(!first.submit(different_schema).await.is_admitted());
    let mut legacy = plugin();
    legacy.manifest.compatibility = None;
    assert!(changed.submit(legacy).await.is_admitted());
}

#[test]
fn digest_covers_manifest_and_all_modules_independent_of_file_enumeration() {
    let mut p = plugin();
    p.modules
        .push(Module::js(id("test/check"), "export default () => true"));
    let digest = p.package_digest();
    assert!(digest.starts_with("sha256:") && digest.len() == 71);
    p.modules.reverse();
    assert_eq!(p.package_digest(), digest);
    let roundtrip: Overlay =
        serde_json::from_str(&serde_json::to_string_pretty(&p).unwrap()).unwrap();
    assert_eq!(roundtrip.package_digest(), digest);
    p.modules[0].source.push(' ');
    assert_ne!(p.package_digest(), digest);
    p.modules[0].source.pop();
    p.manifest.budget = Some(1);
    assert_ne!(p.package_digest(), digest);
}

#[tokio::test]
async fn fixture_effects_are_isolated_and_rejection_keeps_live_generation() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let effects = EffectTable::new(10);
    let lookup = EffectName::new("lookup").unwrap();
    effects
        .register(
            EffectSpec::new(
                lookup.clone(),
                CapabilityId::new("read").unwrap(),
                json!({}),
                json!({}),
                RollbackClass::Idempotent,
            ),
            sync_effect_handler(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(json!("live"))
            }),
        )
        .unwrap();
    let mut title = slot("title", 1);
    title.module.source =
        "export default async function main(x,effects){return await effects.lookup(x)}".into();
    title.grants.push(CapabilityGrant::new(lookup, Value::Null));
    let base = Base::new_named("notes", Version::new(1, 0, 0), vec![title]).unwrap();
    let suite = ContractSuite::new(
        vec![ContractTest {
            name: "lookup",
            slot: id("title"),
            input: json!(1),
            expected: clay_core::Expected::Output(|v| v == "fixture"),
        }],
        |_, _| Ok(json!("fixture")),
    );
    let host = Runtime::new_with_contracts(
        base,
        Arc::new(QuickJsIsolate::new()),
        effects,
        ResourceLimits::default(),
        suite,
    )
    .await
    .unwrap();
    let before = host.generation_id();
    let mut bad = plugin();
    bad.modules[0].source = "export default () => 'wrong'".into();
    let token = host.submit(bad).await.into_admitted().unwrap();
    let error = host.activate(token).await.unwrap_err();
    assert!(error.to_string().contains("host contract 'lookup'"));
    assert_eq!(host.generation_id(), before);
    assert!(host.stack().is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(host.invoke(&id("title"), json!(1)).await.unwrap(), "live");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn declared_slot_versions_are_checked_and_dependencies_survive_recomposition() {
    let runtime = host("notes", 1, 1).await;
    let mut parent = plugin();
    parent.manifest.declares_slots = serde_json::from_value(json!([{
        "id":"helper","contract_version":"2.1.0","input_schema":{}, "output_schema":{}
    }]))
    .unwrap();
    parent
        .modules
        .push(Module::js(id("helper"), "export default x => x"));
    runtime
        .activate(runtime.submit(parent).await.into_admitted().unwrap())
        .await
        .unwrap();
    let mut dependent = plugin();
    dependent.manifest.name = clay_core::OverlayName::new("user/dependent").unwrap();
    let requirements = &mut dependent.manifest.compatibility.as_mut().unwrap().slots;
    requirements.insert(id("helper"), "^1".parse().unwrap());
    assert!(!runtime.submit(dependent.clone()).await.is_admitted());
    dependent
        .manifest
        .compatibility
        .as_mut()
        .unwrap()
        .slots
        .insert(id("helper"), "^2".parse().unwrap());
    runtime
        .activate(runtime.submit(dependent).await.into_admitted().unwrap())
        .await
        .unwrap();
    assert_eq!(
        runtime.inspect().slots[&id("helper")].contract_version,
        Some(Version::new(2, 1, 0))
    );
    let before = runtime.generation_id();
    assert!(runtime.drop(&plugin().manifest.name).await.is_err());
    assert_eq!(runtime.generation_id(), before);
}
