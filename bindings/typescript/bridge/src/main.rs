//! Private JSON-lines transport for the TypeScript host. Only this process
//! owns admission tokens and the runtime. JS guest source is never run by Node.
use clay_core::{
    async_effect_handler, Base, EffectSpec, EffectTable, Error, ModuleId, Overlay, OverlayName,
    ResourceLimits, Runtime, Slot, Version,
};
use clay_isolate_quickjs::QuickJsIsolate;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::{mpsc, oneshot},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Request {
    Open {
        name: String,
        version: Version,
        slots: Vec<Slot>,
        effects: Vec<EffectSpec>,
    },
    Install {
        plugin: Box<Overlay>,
    },
    Invoke {
        slot: ModuleId,
        input: Value,
    },
    Remove {
        name: OverlayName,
    },
    Inspect,
}

type Reply = oneshot::Sender<clay_core::Result<Value>>;
struct Call {
    name: String,
    input: Value,
    reply: Reply,
}

async fn run(
    host: &mut Option<Runtime>,
    request: Request,
    calls: mpsc::Sender<Call>,
) -> clay_core::Result<Value> {
    if let Request::Open {
        name,
        version,
        slots,
        effects,
    } = request
    {
        if host.is_some() {
            return Err(Error::LoadFailed("already open".into()));
        }
        // Reconstruct through the validated constructor. Serde alone cannot
        // check the correspondence between a slot and its entry module.
        let slots = slots
            .into_iter()
            .map(|s| {
                let mut slot = Slot::new(
                    s.id,
                    s.module,
                    s.input_schema,
                    s.output_schema,
                    s.grants,
                    s.budget_ceiling,
                )?;
                slot.contract_version = s.contract_version;
                Ok(slot)
            })
            .collect::<clay_core::Result<Vec<_>>>()?;
        let base = Base::new_named(name, version, slots)?;
        let limits = ResourceLimits::default();
        let table = EffectTable::new(limits.max_effect_calls);
        for spec in effects {
            let name = spec.name.to_string();
            let tx = calls.clone();
            table.register(
                spec,
                async_effect_handler(move |input| {
                    let tx = tx.clone();
                    let name = name.clone();
                    async move {
                        let (reply, result) = oneshot::channel();
                        let disconnected = || Error::InvokeFailed("host disconnected".into());
                        tx.send(Call { name, input, reply })
                            .await
                            .map_err(|_| disconnected())?;
                        result.await.map_err(|_| disconnected())?
                    }
                }),
            )?;
        }
        *host = Some(Runtime::new(base, Arc::new(QuickJsIsolate::new()), table, limits).await?);
        return Ok(Value::Null);
    }
    let runtime = host
        .as_ref()
        .ok_or_else(|| Error::LoadFailed("host not open".into()))?;
    match request {
        Request::Open { .. } => unreachable!(),
        Request::Invoke { slot, input } => runtime.invoke(&slot, input).await,
        Request::Inspect => Ok(json!(runtime.inspect())),
        Request::Remove { name } => {
            runtime.drop(&name).await?;
            Ok(Value::Null)
        }
        Request::Install { plugin } => {
            let report = runtime.submit(*plugin).await;
            let checks = json!(report.checks);
            let token = report
                .into_admitted()
                .ok_or_else(|| Error::AdmissionRejected(checks.to_string()))?;
            runtime.activate(token).await?;
            Ok(checks)
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut runtime = None;
    let mut sequence = 0_u64;
    let (send, mut recv) = mpsc::channel::<Call>(100);
    while let Some(line) = lines.next_line().await? {
        let message: Value = serde_json::from_str(&line)?;
        // A timed-out callback may finish between requests.
        if message.get("reply").is_some() {
            continue;
        }
        let request = match serde_json::from_value(message) {
            Ok(request) => request,
            Err(error) => {
                println!("{}", json!({"error":error.to_string()}));
                continue;
            }
        };
        let operation = run(&mut runtime, request, send.clone());
        tokio::pin!(operation);
        let mut pending = HashMap::new();
        loop {
            tokio::select! {
                result = &mut operation => {
                    let reply = match result {
                        Ok(value) => json!({"result":value}),
                        Err(error) => json!({"error":error.to_string()}),
                    };
                    println!("{reply}");
                    break;
                }
                Some(call) = recv.recv() => {
                    sequence += 1;
                    if !call.reply.is_closed() {
                        pending.insert(sequence, call.reply);
                        println!("{}", json!({"effect":call.name,"id":sequence,"input":call.input}));
                    }
                }
                line = lines.next_line() => {
                    let Some(line) = line? else { return Ok(()) };
                    let message: Value = serde_json::from_str(&line)?;
                    let id = message["reply"].as_u64().ok_or("expected effect reply")?;
                    if let Some(reply) = pending.remove(&id) {
                        let result = match message["error"].as_str() {
                            Some(error) => Err(Error::InvokeFailed(error.into())),
                            None => Ok(message["result"].clone()),
                        };
                        let _ = reply.send(result);
                    }
                }
            }
        }
    }
    Ok(())
}
