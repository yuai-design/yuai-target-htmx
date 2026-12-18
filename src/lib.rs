use base64::Engine;
use serde::{Deserialize, Serialize};
use yuai::html;
use yuai::ir::Bundle;
use yuai::protocol::{InputEvent, OutputBatch};
use yuai::signing;
use yuai::value::Value;
use yuai::vm::Vm;
use yuai_bridge::{BridgeRequest, BridgeResponse};

/// Configuration for rendering a Yuai `Vm` as an htmx-interactive HTML fragment.
#[derive(Debug, Clone)]
pub struct HtmxConfig {
    /// Endpoint receiving htmx events (e.g. `"/_yuai/htmx"`).
    pub event_url: String,
    /// DOM `id` of the swappable root container (e.g. `"yuai-app"`).
    pub root_id: String,
    /// Whether to prepend `<style data-yuai-css>...</style>` on initial renders.
    pub include_css: bool,
}

impl Default for HtmxConfig {
    fn default() -> Self {
        Self {
            event_url: "/_yuai/htmx".into(),
            root_id: "yuai-app".into(),
            include_css: false,
        }
    }
}

/// Incoming htmx event request (from `hx-vals` form/JSON payload).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HtmxEventRequest {
    pub node_id: u32,
    pub event: String,
    pub snapshot: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// Render a server `Vm` as a self-contained htmx HTML fragment carrying an HMAC-signed `.ysnap`
/// so existing htmx frontends can adopt Yuai on the backend with zero frontend rewrite.
pub fn render_htmx_fragment(
    bundle: &Bundle,
    vm: &Vm,
    secret: &[u8],
    config: &HtmxConfig,
) -> Result<String, String> {
    let raw_snap = vm.snapshot().map_err(|e| format!("snapshot failed: {e}"))?;
    let signed = signing::sign_snapshot(&raw_snap, secret);
    let snap_b64 = base64::engine::general_purpose::STANDARD.encode(signed);

    let mut out = String::new();
    if config.include_css {
        let css = html::compile_css(bundle);
        if !css.trim().is_empty() {
            out.push_str("<style data-yuai-css>");
            out.push_str(&css);
            out.push_str("</style>\n");
        }
    }
    out.push_str(&format!(
        "<div id=\"{}\" data-yuai-root data-yuai-htmx>",
        escape_attr(&config.root_id)
    ));
    let base_html = html::render_nodes_html(&vm.rendered);
    out.push_str(&inject_htmx_attrs(&base_html, &snap_b64, config));
    out.push_str("</div>");
    Ok(out)
}

/// Statelessly handle an htmx event: verify the signed snapshot, restore the `Vm`,
/// dispatch the `UserEvent`, resolve any emitted source demands/commands via `resolve`,
/// and return the freshly rendered htmx HTML fragment with an updated signed snapshot.
pub fn handle_htmx_event<F>(
    bundle: Bundle,
    secret: &[u8],
    req: &HtmxEventRequest,
    config: &HtmxConfig,
    mut resolve: F,
) -> Result<String, String>
where
    F: FnMut(&BridgeRequest) -> Option<BridgeResponse>,
{
    let signed = base64::engine::general_purpose::STANDARD
        .decode(&req.snapshot)
        .map_err(|e| format!("invalid base64 snapshot: {e}"))?;
    let mut vm = Vm::restore_signed(bundle.clone(), &signed, secret)?;

    let mut batch = vm.dispatch(InputEvent::UserEvent {
        node_id: req.node_id,
        event: req.event.clone(),
        payload: Value::from_json(&req.payload),
    });

    for _round in 0..8 {
        let requests = BridgeRequest::from_output_batch(&batch);
        if requests.is_empty() {
            break;
        }
        let mut next_batch = OutputBatch::default();
        let mut progressed = false;
        for br in &requests {
            if let Some(resp) = resolve(br) {
                if let Some(ev) = resp.to_input_event() {
                    let b = vm.dispatch(ev);
                    next_batch.demands.extend(b.demands);
                    next_batch.commands.extend(b.commands);
                    progressed = true;
                }
            }
        }
        if !progressed {
            break;
        }
        batch = next_batch;
    }

    render_htmx_fragment(&bundle, &vm, secret, config)
}

fn inject_htmx_attrs(html_str: &str, snap_b64: &str, config: &HtmxConfig) -> String {
    let mut out = String::with_capacity(html_str.len() + 256);
    let mut rest = html_str;
    while let Some(pos) = rest.find("data-y=\"") {
        out.push_str(&rest[..pos]);
        let after_id = &rest[pos + 8..];
        let Some(id_end) = after_id.find('"') else {
            out.push_str(&rest[pos..]);
            return out;
        };
        let node_id = &after_id[..id_end];
        let after_id_attr = &after_id[id_end + 1..];

        if let Some(on_rest) = after_id_attr.strip_prefix(" data-y-on=\"") {
            if let Some(on_end) = on_rest.find('"') {
                let events = &on_rest[..on_end];
                let primary_event = events.split(',').next().unwrap_or("click").trim();
                let trigger = match primary_event {
                    "input" => "input changed delay:150ms",
                    other => other,
                };
                let vals = serde_json::json!({
                    "node_id": node_id.parse::<u32>().unwrap_or(0),
                    "event": primary_event,
                    "snapshot": snap_b64,
                })
                .to_string();
                out.push_str(&format!(
                    "data-y=\"{}\" data-y-on=\"{}\" hx-post=\"{}\" hx-target=\"#{}\" hx-swap=\"outerHTML\" hx-trigger=\"{}\" hx-vals='{}'",
                    node_id,
                    escape_attr(events),
                    escape_attr(&config.event_url),
                    escape_attr(&config.root_id),
                    escape_attr(trigger),
                    vals.replace('\'', "&#39;"),
                ));
                rest = &on_rest[on_end + 1..];
                continue;
            }
        }

        out.push_str("data-y=\"");
        out.push_str(node_id);
        out.push('"');
        rest = after_id_attr;
    }
    out.push_str(rest);
    out
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use yuai::protocol::{RenderedNode, Route};
    use yuai_bridge::{HandoffEnvelope, HandoffMode};

    fn find_all_tag_ids(nodes: &[RenderedNode], target: &str) -> Vec<u32> {
        let mut out = Vec::new();
        for n in nodes {
            if let RenderedNode::Element {
                id, tag, children, ..
            } = n
            {
                if tag == target {
                    out.push(*id);
                }
                out.extend(find_all_tag_ids(children, target));
            }
        }
        out
    }

    #[test]
    fn htmx_fragment_and_stateless_event_roundtrip() {
        let src = r##"
use generic.*
source Greeter {
  query greeting(name: String) : String
  command rename(next: String) : Result(String, String) invalidates [greeting]
}

component Main {
  signal greeting => Greeter.greeting(name: "htmx")
  signal rename = Greeter.rename

  render {
    <Column>
      {when greeting {
        Ready(msg) => <Text>"remote:#{msg}"</Text>
      }}
      <Button onClick={rename(next: "Yuai")}>"Rename"</Button>
    </Column>
  }
}
"##;
        let bundle = yuai::compile(src).expect("compile");
        let secret = b"htmx-secret";

        let (mut vm, init_batch) = Vm::init(bundle.clone(), Route::default());
        let init_reqs = BridgeRequest::from_output_batch(&init_batch);
        let demand_id = match &init_reqs[0] {
            BridgeRequest::Subscribe { demand_id, .. } => demand_id.clone(),
            other => panic!("expected Subscribe, got {other:?}"),
        };
        let _ = vm.dispatch(
            BridgeResponse::DataResult {
                demand_id,
                ok: true,
                value: serde_json::json!("Hello htmx"),
            }
            .to_input_event()
            .unwrap(),
        );

        let cfg = HtmxConfig {
            event_url: "/_yuai/htmx".into(),
            root_id: "yuai-app".into(),
            include_css: false,
        };
        let html = render_htmx_fragment(&bundle, &vm, secret, &cfg).expect("render htmx");
        assert!(html.contains("hx-post=\"/_yuai/htmx\""));
        assert!(html.contains("hx-target=\"#yuai-app\""));
        assert!(html.contains("hx-swap=\"outerHTML\""));
        assert!(html.contains("remote:Hello htmx"));

        let env = HandoffEnvelope::from_vm(&vm, secret, "/app.ybc", "/_yuai/bridge", HandoffMode::Server).unwrap();
        let btns = find_all_tag_ids(&vm.rendered, "Button");
        let req = HtmxEventRequest {
            node_id: btns[0],
            event: "click".into(),
            snapshot: env.snapshot,
            payload: serde_json::Value::Null,
        };

        let updated = handle_htmx_event(bundle.clone(), secret, &req, &cfg, |br| match br {
            BridgeRequest::Command { command_id, .. } => Some(BridgeResponse::CommandResult {
                command_id: *command_id,
                ok: true,
                value: serde_json::json!("Hi Yuai"),
            }),
            BridgeRequest::Refresh { demand_id, .. } => Some(BridgeResponse::DataResult {
                demand_id: demand_id.clone(),
                ok: true,
                value: serde_json::json!("Hi Yuai via htmx"),
            }),
            _ => None,
        })
        .expect("handle htmx event");
        assert!(updated.contains("remote:Hi Yuai via htmx"), "{updated}");

        // Tampered snapshot rejected
        let mut bad = req.clone();
        bad.snapshot = "AAAA".into();
        assert!(handle_htmx_event(bundle, secret, &bad, &cfg, |_| None).is_err());
    }
}
