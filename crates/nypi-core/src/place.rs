//! The place a thread's device tools run at (docs/devices.md, decisions D66 and D67 part 5): a
//! node, and a folder on that node's device. Reading a file, running a command, and editing are
//! things a device does, so the agent does not hold those tools: it holds what the place's node
//! declares, and each call goes to the node, which carries it out and says what happened. The
//! tools that are Lucia's own (memory, schedules, goals, delegation, her self-prompt) are not a
//! device's and stay with the runtime.
//!
//! A place on this computer uses the node that lives in this process: the call is a function
//! call, and the tools are the ones in `tools/`, registered into the node from where they are
//! written. A place on another device uses a node the hub reaches over a link (`remote`): the
//! same `Call` and `FromNode` messages, and the tools that node declared.
//!
//! A place can be routed (decision D79). A runtime that was given the hub's devices
//! (`DeviceLookup`) works where its run's focus is: a folder on this computer or on a device,
//! set for each run from where the owner was when they asked. The place itself holds no focus
//! (decision D129): each call carries its run's in its `ToolContext`, and each gate is told it,
//! so a worker's task and chat's quick reads never move each other. Its device tools also take an
//! optional `device`, so one task can use a second device for a call, and `on_device` reaches
//! the tools only some device has. Whichever node carries a call out judges it by its own
//! rules; the hub's Inspector judges the same call against the same target (`CallTarget`).
//!
//! This computer is one node (decision D129, `device::local_node`): the place's own folder and
//! any other folder here go to the same node, which makes each call's tool for the folder it
//! names and judges it by this machine's own guard.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nypi_agent::{AgentEvent, ExecutionMode, Tool, ToolContext, ToolOutput};
use nypi_ai::{ContentBlock, ToolDefinition};
use nypi_node::proto::{Block, Call, CallResult, FromNode, Report, ToolDeclaration};
use nypi_node::{CallContext, NodeLink, NodeTool};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::ledger::TaskId;

pub use nypi_agent::Focus;

/// The tools every computer's node offers (docs/devices.md section 8), besides the command
/// tools its settings add.
pub const DEVICE_TOOLS: [&str; 7] = ["read", "write", "edit", "bash", "grep", "find", "ls"];

/// How long a finished tool's last partial outputs get to be passed on.
const FLUSH: std::time::Duration = std::time::Duration::from_millis(200);

/// A folder on another device, by the device's name: where a conversation at that device works.
/// Its tasks and schedules record it, so a resumed task or a fired prompt goes back to the device
/// and not to the folder where the hub keeps the conversation.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct DeviceFolder {
    pub device: String,
    pub folder: String,
}

impl DeviceFolder {
    /// `focus` as a task or a schedule records it, when it is on another device.
    pub fn of(focus: &Focus) -> Option<DeviceFolder> {
        focus.device.as_ref().map(|device| DeviceFolder { device: device.clone(), folder: focus.folder.clone() })
    }
}

impl std::fmt::Display for DeviceFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} on {}", self.folder, self.device)
    }
}

/// A place on a node the hub reaches over a link: what a runtime is given to work there.
#[derive(Clone)]
pub struct Remote {
    pub node: Arc<dyn NodeLink>,
    /// The folder on that node's device.
    pub folder: String,
}

/// A device the hub knows, as a runtime is told of it.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub name: String,
    /// `computer`, `android`, `iphone`.
    pub kind: String,
    pub system: String,
    /// The user's home folder there, when its node said.
    pub home: Option<String>,
    pub connected: bool,
    pub tools: Vec<ToolDeclaration>,
    /// The coding harnesses its node hosts (decision D110).
    pub harnesses: Vec<nypi_node::proto::HarnessDeclaration>,
}

/// The hub's devices, as a runtime reaches them. `nypi-hub` implements it on its register of
/// nodes; nothing here knows how a device is linked.
pub trait DeviceLookup: Send + Sync {
    /// Every device the hub knows besides the machine it runs on, connected or not.
    fn devices(&self) -> Vec<DeviceInfo>;
    /// The node of the device named `device`, or why it cannot be reached now.
    fn node(&self, device: &str) -> Result<Arc<dyn NodeLink>, String>;
}

/// Where one call is carried out, for whoever judges it: the folder its paths are relative to,
/// and the device when that is not this computer (with the user's home there, when known).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CallTarget {
    pub device: Option<String>,
    pub home: Option<PathBuf>,
    pub folder: PathBuf,
}

/// Where a coding harness runs (decision D110): the node that starts it, its folder there, and
/// the target its own actions are judged against (None: this computer).
pub struct HarnessSite {
    pub node: Arc<dyn NodeLink>,
    pub folder: String,
    pub target: Option<CallTarget>,
}

/// The tool that reaches what only some device offers.
pub const ON_DEVICE: &str = "on_device";

pub struct Place {
    /// The place's own node: this computer in this process, or the device a remote place is on.
    node: Arc<dyn NodeLink>,
    folder: String,
    /// The task the thread is running, named on each call.
    task: Arc<Mutex<Option<TaskId>>>,
    /// The hub's other devices, when this place is routed.
    devices: Option<Arc<dyn DeviceLookup>>,
    /// This computer as a node that works in whichever folder a call names: the place's own
    /// node when the place is here, else what a routed place uses for a folder here.
    here: Option<Arc<dyn NodeLink>>,
    /// Whether the place's own node is the computer the hub runs on.
    local: bool,
    /// The tools a routed place's own node declares (see `carries`).
    carried: HashSet<String>,
}

/// Where a call goes.
struct Route {
    node: Arc<dyn NodeLink>,
    folder: String,
}

/// A target as the place reaches it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Where {
    /// The place's own node and folder.
    Own,
    /// Another folder of the computer the hub runs on.
    Here(String),
    /// A folder on a named device.
    Device(String, String),
}

/// How a call is to be judged (see `Place::judged`).
#[derive(Clone, Debug, PartialEq)]
pub struct Judged {
    pub target: Option<CallTarget>,
    /// The tool and the arguments a node would be sent; None for a tool no node carries out.
    pub call: Option<(String, Value)>,
}

/// One call of a place's tool, read once (`Place::resolve`): where it goes, and exactly what the
/// node there is sent.
struct Resolved {
    at: Where,
    /// A device was named, and so this folder there, when one was.
    device: Option<String>,
    folder: Option<String>,
    tool: String,
    arguments: Value,
}

impl Place {
    /// This computer's node at `folder` (decision D129): the node makes each call's tool for the
    /// folder the call names, so the place's own folder and any other folder here are the same
    /// node's. The agent's tools are `tools`.
    pub fn local(folder: &Path, node: Arc<dyn NodeLink>, task: Arc<Mutex<Option<TaskId>>>) -> Arc<Place> {
        Arc::new(Place {
            node: node.clone(),
            folder: folder.display().to_string(),
            task,
            devices: None,
            here: Some(node),
            local: true,
            carried: HashSet::new(),
        })
    }

    /// The tools named in `names` that the place's node declares, as the agent calls them, in the
    /// order of `names`.
    pub fn tools(self: &Arc<Self>, names: &[String]) -> Vec<Arc<dyn Tool>> {
        let declared = self.node.report().tools;
        names
            .iter()
            .filter_map(|name| declared.iter().find(|declaration| declaration.name == *name))
            .map(|declaration| {
                Arc::new(AtPlace { place: self.clone(), declaration: declaration.clone() }) as Arc<dyn Tool>
            })
            .collect()
    }

    /// A folder on a node the hub reaches over a link, and the tools that node declared, as the
    /// agent calls them.
    pub fn remote(
        node: Arc<dyn NodeLink>,
        folder: &str,
        task: Arc<Mutex<Option<TaskId>>>,
    ) -> (Arc<Place>, Vec<Arc<dyn Tool>>) {
        let declared = node.report().tools;
        let place = Arc::new(Place {
            node,
            folder: folder.to_string(),
            task,
            devices: None,
            here: None,
            local: false,
            carried: HashSet::new(),
        });
        let tools = declared
            .into_iter()
            .map(|declaration| Arc::new(AtPlace { place: place.clone(), declaration }) as Arc<dyn Tool>)
            .collect();
        (place, tools)
    }

    /// The name of the device this place is on.
    pub fn device(&self) -> String {
        self.node.report().identity.name
    }

    /// What the place's node says about itself: the hub's register of nodes is made of these.
    pub fn report(&self) -> Report {
        self.node.report()
    }

    /// The place's own folder, whatever the current focus.
    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// The same place, routed: its tools (`tools`, as `local` or `remote` left them) take an
    /// optional `device` and follow each run's focus. `here` is this computer as a node for any
    /// folder; a place here is that node already. Returns the place and the `on_device` tool.
    pub fn routed(
        self: Arc<Self>,
        tools: &mut [Arc<dyn Tool>],
        devices: Arc<dyn DeviceLookup>,
        here: Option<Arc<dyn NodeLink>>,
    ) -> (Arc<Place>, Arc<dyn Tool>) {
        let place = Arc::new(Place {
            node: self.node.clone(),
            folder: self.folder.clone(),
            task: self.task.clone(),
            devices: Some(devices),
            here: self.here.clone().or(here),
            local: self.local,
            carried: self.node.report().tools.into_iter().map(|tool| tool.name).collect(),
        });
        for tool in tools.iter_mut() {
            let ToolDefinition { name, description, parameters } = tool.definition();
            if place.carried.contains(&name) {
                let sequential = tool.execution_mode() == ExecutionMode::Sequential;
                let declaration = ToolDeclaration { name, description, parameters, sequential };
                *tool = Arc::new(AtPlace { place: place.clone(), declaration });
            }
        }
        let on_device = Arc::new(OnDevice { place: place.clone() });
        (place, on_device)
    }

    pub fn is_routed(&self) -> bool {
        self.devices.is_some()
    }

    /// How this place reaches the hub's devices, for a runtime that works for it (a native
    /// specialist delegated to at a device, decision D83).
    pub fn lookup(&self) -> Option<Arc<dyn DeviceLookup>> {
        self.devices.clone()
    }

    /// The hub's other devices, as this place knows them.
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.devices.as_ref().map(|devices| devices.devices()).unwrap_or_default()
    }

    /// Where a run asked to work at `focus` works, as this place reaches it: None for the
    /// place's own folder, and always for a place that is not routed.
    pub fn focus_of(&self, focus: Option<Focus>) -> Option<Focus> {
        self.devices.as_ref()?;
        focus.filter(|focus| self.at(focus) != Where::Own)
    }

    /// What the folder a run at `focus` works in says about how to work in it, when that folder
    /// is on another device: read there, by that device's node (decision D80). None for a folder
    /// on this computer (whose files the runtime reads itself), and when the device cannot be asked.
    pub async fn remote_context(&self, focus: Option<&Focus>) -> Option<nypi_node::proto::PlaceContext> {
        let on_a_device = match focus {
            Some(focus) => matches!(self.at(focus), Where::Device(..)),
            None => !self.local,
        };
        if !on_a_device {
            return None;
        }
        let route = self.route(self.whereabouts(focus, None)).ok()?;
        route.node.place_context(&route.folder).await
    }

    fn own_name(&self) -> String {
        self.node.report().identity.name
    }

    /// The name of the computer the hub runs on, when this place can reach it.
    pub fn here_name(&self) -> Option<String> {
        match (&self.here, self.local) {
            (Some(here), _) => Some(here.report().identity.name),
            (None, true) => Some(self.own_name()),
            (None, false) => None,
        }
    }

    /// Where `focus` is, as this place reaches it.
    fn at(&self, focus: &Focus) -> Where {
        let on_this_computer = match &focus.device {
            None => true,
            Some(device) => self.here_name().as_deref() == Some(device.as_str()),
        };
        if on_this_computer {
            return match self.local && focus.folder == self.folder {
                true => Where::Own,
                false => Where::Here(focus.folder.clone()),
            };
        }
        let device = focus.device.clone().unwrap_or_default();
        match !self.local && device == self.own_name() && focus.folder == self.folder {
            true => Where::Own,
            false => Where::Device(device, focus.folder.clone()),
        }
    }

    /// Where a call of a run at `focus` goes: to the device it names, else to the focus, else to
    /// the place itself.
    fn whereabouts(&self, focus: Option<&Focus>, device: Option<&str>) -> Where {
        let current = focus.map_or(Where::Own, |focus| self.at(focus));
        let Some(device) = device.map(str::trim).filter(|device| !device.is_empty()) else { return current };
        let current_device = match &current {
            Where::Own => Some(self.own_name()),
            Where::Here(_) => self.here_name(),
            Where::Device(name, _) => Some(name.clone()),
        };
        if current_device.as_deref() == Some(device) {
            // Naming the device the run is on already changes nothing.
            return current;
        }
        if self.here_name().as_deref() == Some(device) {
            // This computer, from a run that works elsewhere: the place's own folder when it
            // is here, else the user's home.
            return match self.local {
                true => Where::Own,
                false => Where::Here(dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")).display().to_string()),
            };
        }
        if !self.local && device == self.own_name() {
            return Where::Own;
        }
        // Another device, at the user's home there (the call's paths should be absolute).
        let home = self.devices.as_ref().and_then(|devices| devices.node(device).ok()?.report().identity.home);
        Where::Device(device.to_string(), home.unwrap_or_else(|| "/".to_string()))
    }

    fn route(&self, at: Where) -> Result<Route, String> {
        match at {
            Where::Own => Ok(Route { node: self.node.clone(), folder: self.folder.clone() }),
            Where::Here(folder) => match &self.here {
                Some(here) => Ok(Route { node: here.clone(), folder }),
                None => Err("this conversation cannot work in another folder of this computer".to_string()),
            },
            Where::Device(name, folder) if !self.local && name == self.own_name() => {
                Ok(Route { node: self.node.clone(), folder })
            }
            Where::Device(name, folder) => match &self.devices {
                Some(devices) => Ok(Route { node: devices.node(&name)?, folder }),
                None => Err(format!("no device named {name} is known here")),
            },
        }
    }

    /// The node a coding harness for a run at `focus` runs on, the folder there, and the target
    /// its own actions are judged against (None: the place's own folder on this computer). A
    /// harness in another folder here is judged against that folder (its relative paths are its
    /// working directory's), one on another device against that device's home and folder.
    pub fn node_for(&self, focus: Option<&Focus>) -> Result<HarnessSite, String> {
        let device = focus.and_then(|focus| focus.device.as_deref());
        let route = self.route(self.whereabouts(focus, device))?;
        let name = route.node.report().identity.name;
        let here = self.here_name();
        let remote = here.as_deref() != Some(name.as_str()) && !(self.local && Arc::ptr_eq(&route.node, &self.node));
        let target = match remote {
            true => Some(CallTarget {
                device: Some(name.clone()),
                home: route.node.report().identity.home.map(PathBuf::from),
                folder: PathBuf::from(&route.folder),
            }),
            false if !(self.local && route.folder == self.folder) => {
                Some(CallTarget { device: None, home: None, folder: PathBuf::from(&route.folder) })
            }
            false => None,
        };
        Ok(HarnessSite { node: route.node, folder: route.folder, target })
    }

    /// The name of the device a run at `focus` works on.
    pub fn device_name_at(&self, focus: Option<&Focus>) -> String {
        match focus.map(|focus| self.at(focus)) {
            Some(Where::Device(name, _)) => name,
            Some(Where::Here(_)) => self.here_name().unwrap_or_else(|| self.own_name()),
            _ => self.own_name(),
        }
    }

    /// Whether a call of `tool` is a node's to carry out: `on_device`, a device tool, or another
    /// tool the place's own node declares (a command tool).
    fn carries(&self, tool: &str) -> bool {
        tool == ON_DEVICE || DEVICE_TOOLS.contains(&tool) || self.carried.contains(tool)
    }

    /// Read a call of `tool` with `arguments`, made by a run at `focus`: the one place where the
    /// device, the folder, and the tool and arguments `on_device` carries are taken from what
    /// the model wrote. What is judged (`judged`) and what is carried out (`AtPlace`, `OnDevice`)
    /// both come from here, so a spelling one of them reads otherwise (`" bash "`, a blank
    /// device) cannot pass one and reach the other (decision D133).
    fn resolve(&self, focus: Option<&Focus>, tool: &str, arguments: &Value) -> Resolved {
        let text = |key: &str| arguments[key].as_str().map(str::trim).filter(|text| !text.is_empty());
        // Only a routed place's own tools say where they go: the same words in another tool's
        // arguments are that tool's, and do not move where it is judged.
        let routed = self.is_routed() && self.carries(tool);
        let device = text("device").filter(|_| routed).map(str::to_string);
        // A folder counts with a device named.
        let folder = text("folder").filter(|_| device.is_some()).map(str::to_string);
        let at = self.whereabouts(focus, device.as_deref());
        let (tool, sent) = if tool == ON_DEVICE {
            let inner = arguments.get("arguments").filter(|inner| inner.is_object()).cloned();
            (text("tool").unwrap_or_default(), inner.unwrap_or_else(|| serde_json::json!({})))
        } else {
            let mut sent = arguments.clone();
            if routed && let Some(object) = sent.as_object_mut() {
                object.remove("device");
                object.remove("folder");
            }
            (tool, sent)
        };
        // The fix-ups the node would apply, applied before anyone judges the call: the device
        // tools' own, and, for a node in this process, its tool's.
        let sent = crate::tools::prepare_device_arguments(tool, sent);
        let sent = match self.route(at.clone()) {
            Ok(route) => route.node.prepare(tool, sent),
            Err(_) => sent,
        };
        Resolved { at, device, folder, tool: tool.to_string(), arguments: sent }
    }

    /// Where `resolved` is carried out: its route, at the folder it names.
    fn route_of(&self, resolved: &Resolved) -> Result<Route, String> {
        let mut route = self.route(resolved.at.clone())?;
        if let Some(folder) = &resolved.folder {
            route.folder = folder.clone();
        }
        Ok(route)
    }

    /// How the Inspector is to judge a call of `tool` with `arguments` made by a run at `focus`:
    /// the target the call is carried out at (None for the place's own folder), and what the
    /// node there is sent. None for a place that is not routed, and for a tool no node carries
    /// out in a run at the place itself.
    pub fn judged(&self, focus: Option<&Focus>, tool: &str, arguments: &Value) -> Option<Judged> {
        self.devices.as_ref()?;
        let resolved = self.resolve(focus, tool, arguments);
        let mut target = match resolved.at {
            // A folder named with a device is where the call works, even on the run's own device.
            Where::Own if resolved.folder.is_some() => {
                let device = (!self.local).then(|| self.own_name());
                let home = device.as_ref().and_then(|_| self.node.report().identity.home).map(PathBuf::from);
                Some(CallTarget { device, home, folder: self.folder.clone().into() })
            }
            Where::Own => None,
            Where::Here(folder) => Some(CallTarget { device: None, home: None, folder: PathBuf::from(folder) }),
            Where::Device(name, folder) => {
                let home = self.devices.as_ref().and_then(|devices| devices.node(&name).ok()?.report().identity.home);
                Some(CallTarget { device: Some(name), home: home.map(PathBuf::from), folder: PathBuf::from(folder) })
            }
        };
        // `on_device` may name a folder of its own, and so may a device tool that names its
        // device (decision D111): the call is judged where it works.
        if let (Some(target), Some(folder)) = (&mut target, resolved.folder) {
            target.folder = PathBuf::from(folder);
        }
        let call = self.carries(tool).then_some((resolved.tool, resolved.arguments));
        (target.is_some() || call.is_some()).then_some(Judged { target, call })
    }

    /// Send one call to wherever it goes and wait for its end.
    async fn carry_out(&self, route: Route, tool: &str, arguments: Value, ctx: &ToolContext) -> ToolOutput {
        // New for every call: a node carries out an id once, and a model may repeat its own.
        let id = format!("c-{}", uuid::Uuid::now_v7().simple());
        let call = Call {
            id: id.clone(),
            task: self.task.lock().unwrap().as_ref().map(|task| task.0.clone()),
            tool: tool.to_string(),
            arguments,
            folder: route.folder.clone(),
        };
        let (events, mut heard) = mpsc::unbounded_channel();
        let running = route.node.call(call, events);
        tokio::pin!(running);
        let mut ended = None;
        let mut withdrawn = false;
        let take = |event: FromNode, ended: &mut Option<FromNode>| match event {
            FromNode::Output { partial, .. } => ctx.update(output_of(partial)),
            FromNode::Started { .. } => {}
            end => *ended = Some(end),
        };
        loop {
            tokio::select! {
                _ = &mut running => break,
                Some(event) = heard.recv() => take(event, &mut ended),
                _ = ctx.cancel.cancelled(), if !withdrawn => {
                    withdrawn = true;
                    route.node.cancel(&id);
                }
            }
        }
        while let Ok(event) = heard.try_recv() {
            take(event, &mut ended);
        }
        match ended {
            Some(FromNode::Finished { result, .. }) => output_of(result),
            // The device's own rules said no: a result the model reads, like any refusal.
            Some(FromNode::Refused { reason, .. }) => {
                let device = route.node.report().identity.name;
                ToolOutput::error(format!("{tool} was not carried out on {device}: {reason}"))
            }
            _ => ToolOutput::error(format!("{tool} ended without a result")),
        }
    }
}

/// The `<devices>` section of the prompt: the hub's other devices and what each offers beyond
/// files and the shell. None when there is no other device to speak of.
pub fn devices_section(this_computer: &str, devices: &[DeviceInfo]) -> Option<String> {
    if devices.is_empty() {
        return None;
    }
    let mut lines = vec![format!(
        "Your devices besides this computer ({this_computer}). The file and shell tools take `device` to run one \
         call on a connected computer; `on_device` calls a tool only that device offers. Each device applies its own \
         rules to what you ask of it, and a device that is not connected cannot be reached until it is back."
    )];
    for device in devices {
        let system = if device.system.is_empty() { String::new() } else { format!(", {}", device.system) };
        let home = device.home.as_ref().map(|home| format!(", home {home}")).unwrap_or_default();
        let state = if device.connected { "connected" } else { "not connected" };
        let hosts: Vec<&str> =
            device.harnesses.iter().filter(|harness| harness.available).map(|harness| harness.name.as_str()).collect();
        let hosts = if hosts.is_empty() { String::new() } else { format!(", coding agents: {}", hosts.join(", ")) };
        lines.push(format!("- {} ({}{system}): {state}{home}{hosts}", device.name, device.kind));
        for tool in device.tools.iter().filter(|tool| !DEVICE_TOOLS.contains(&tool.name.as_str())) {
            let description: String = tool.description.split_whitespace().collect::<Vec<_>>().join(" ");
            lines.push(format!("  - {}: {description} Takes: {}", tool.name, tool.parameters));
        }
    }
    Some(lines.join("\n"))
}

/// The `device` parameter a routed place's tools take.
fn with_device_parameter(mut parameters: Value) -> Value {
    if let Some(properties) = parameters.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert(
            "device".into(),
            serde_json::json!({
                "type": "string",
                "description": "Run this call on another connected device (a name from <devices>) instead of where \
                                this task works. Relative paths then start at the user's home there, so give absolute \
                                paths. Leave it out for the task's own place.",
            }),
        );
    }
    parameters
}

/// A tool written for this machine, as the node runs it.
pub(crate) struct OnNode(pub(crate) Arc<dyn Tool>);

#[async_trait]
impl NodeTool for OnNode {
    fn declaration(&self) -> ToolDeclaration {
        let ToolDefinition { name, description, parameters } = self.0.definition();
        let sequential = self.0.execution_mode() == ExecutionMode::Sequential;
        ToolDeclaration { name, description, parameters, sequential }
    }

    fn prepare(&self, arguments: Value) -> Value {
        self.0.prepare_arguments(arguments)
    }

    async fn run(&self, arguments: Value, call: CallContext) -> CallResult {
        // What the tool streams as partial output goes out as the call's output.
        let (sink, mut updates) = mpsc::unbounded_channel::<AgentEvent>();
        let name = self.0.definition().name;
        let context = ToolContext::new(call.id.clone(), name, call.cancel.clone(), sink);
        let relay = tokio::spawn({
            let call = call.clone();
            async move {
                while let Some(event) = updates.recv().await {
                    if let AgentEvent::ToolExecutionUpdate { partial, .. } = event {
                        call.output(result_of(partial));
                    }
                }
            }
        });
        let output = match self.0.execute(arguments, context).await {
            Ok(output) => output,
            Err(error) => ToolOutput::error(format!("{error:#}")),
        };
        // The tool is done and has let go of its context: what it sent last is passed on first.
        let _ = tokio::time::timeout(FLUSH, relay).await;
        result_of(output)
    }
}

/// A tool of the place, as the agent calls it.
struct AtPlace {
    place: Arc<Place>,
    declaration: ToolDeclaration,
}

#[async_trait]
impl Tool for AtPlace {
    fn definition(&self) -> ToolDefinition {
        let parameters = self.declaration.parameters.clone();
        ToolDefinition {
            name: self.declaration.name.clone(),
            description: self.declaration.description.clone(),
            parameters: if self.place.is_routed() { with_device_parameter(parameters) } else { parameters },
        }
    }

    fn execution_mode(&self) -> ExecutionMode {
        if self.declaration.sequential { ExecutionMode::Sequential } else { ExecutionMode::Parallel }
    }

    fn prepare_arguments(&self, mut arguments: Value) -> Value {
        // A node over a link cannot be asked without a round trip, so the device tools' own
        // fix-ups are applied here too; a node in this process applies its tool's as well.
        let name = &self.declaration.name;
        let mut take = |key: &str| {
            let object = arguments.as_object_mut().filter(|_| self.place.is_routed())?;
            object.remove(key)?.as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_string)
        };
        let (device, folder) = (take("device"), take("folder"));
        let mut prepared = self.place.node.prepare(name, crate::tools::prepare_device_arguments(name, arguments));
        if let Some(object) = prepared.as_object_mut() {
            if let Some(device) = device {
                object.insert("device".into(), Value::String(device));
            }
            if let Some(folder) = folder {
                object.insert("folder".into(), Value::String(folder));
            }
        }
        prepared
    }

    async fn execute(&self, arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let place = &self.place;
        let call = place.resolve(ctx.focus.as_ref(), &self.declaration.name, &arguments);
        Ok(match place.route_of(&call) {
            Ok(route) => place.carry_out(route, &call.tool, call.arguments, &ctx).await,
            Err(why) => ToolOutput::error(format!("{} was not carried out: {why}", call.tool)),
        })
    }
}

/// Any tool a connected device declares, called by the device's name: how the agent reaches
/// what only that device has (a phone's screen, its notifications).
struct OnDevice {
    place: Arc<Place>,
}

#[async_trait]
impl Tool for OnDevice {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: ON_DEVICE.into(),
            description: "Call a tool that a connected device offers, by the device's name. <devices> lists each \
                          device and the tools only it has, with what they take. For files and the shell on another \
                          device, use the usual tools with `device` instead."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "device": { "type": "string", "description": "The device's name, from <devices>" },
                    "tool": { "type": "string", "description": "The tool's name as that device declares it" },
                    "arguments": { "type": "object", "description": "The tool's arguments" },
                    "folder": { "type": "string", "description": "Folder on the device to work in (default: the user's home there)" }
                },
                "required": ["device", "tool"]
            }),
        }
    }

    fn execution_mode(&self) -> ExecutionMode {
        // What a device's own tool does is not known here: one at a time.
        ExecutionMode::Sequential
    }

    async fn execute(&self, arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let call = self.place.resolve(ctx.focus.as_ref(), ON_DEVICE, &arguments);
        let Some(device) = call.device.clone().filter(|_| !call.tool.is_empty()) else {
            return Ok(ToolOutput::error("on_device needs `device` and `tool`"));
        };
        let tool = call.tool.clone();
        let route = match self.place.route_of(&call) {
            Ok(route) => route,
            Err(why) => return Ok(ToolOutput::error(format!("{tool} was not carried out: {why}"))),
        };
        let offered: Vec<String> = route.node.report().tools.into_iter().map(|declared| declared.name).collect();
        if !offered.contains(&tool) {
            return Ok(ToolOutput::error(format!(
                "{device} offers no tool named {tool}. It offers: {}",
                offered.join(", ")
            )));
        }
        Ok(self.place.carry_out(route, &tool, call.arguments, &ctx).await)
    }
}

fn result_of(output: ToolOutput) -> CallResult {
    let content = output
        .content
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(Block::Text { text }),
            ContentBlock::Image { data, mime_type } => Some(Block::Image { data, mime_type }),
            // A tool's result holds what it produced, never a model's own turn.
            ContentBlock::Thinking { .. } | ContentBlock::ToolCall { .. } => None,
        })
        .collect();
    CallResult { content, details: output.details, is_error: output.is_error, terminate: output.terminate }
}

fn output_of(result: CallResult) -> ToolOutput {
    let content = result
        .content
        .into_iter()
        .map(|block| match block {
            Block::Text { text } => ContentBlock::text(text),
            Block::Image { data, mime_type } => ContentBlock::Image { data, mime_type },
        })
        .collect();
    ToolOutput { content, details: result.details, is_error: result.is_error, terminate: result.terminate }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_ai::text_of;
    use nypi_node::Node;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    /// A device tool that streams, fixes up its arguments, and can fail or wait.
    struct Count;

    #[async_trait]
    impl Tool for Count {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "ls".into(),
                description: "List a folder".into(),
                parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            }
        }

        fn execution_mode(&self) -> ExecutionMode {
            ExecutionMode::Sequential
        }

        fn prepare_arguments(&self, arguments: Value) -> Value {
            match arguments.get("dir").cloned() {
                Some(dir) => json!({ "path": dir }),
                None => arguments,
            }
        }

        async fn execute(&self, arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
            match arguments["path"].as_str().unwrap_or_default() {
                "missing" => anyhow::bail!("no such folder"),
                "slow" => {
                    ctx.cancel.cancelled().await;
                    Ok(ToolOutput::error("stopped"))
                }
                path => {
                    ctx.update(ToolOutput::text("reading"));
                    Ok(ToolOutput::text(format!("2 entries in {path}")).with_details(json!({ "entries": 2 })))
                }
            }
        }
    }

    /// Lucia's own: not a device's, so it stays as it is.
    struct Remember;

    #[async_trait]
    impl Tool for Remember {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition { name: "memory".into(), description: String::new(), parameters: json!({}) }
        }

        async fn execute(&self, _: Value, _: ToolContext) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::text("remembered"))
        }
    }

    fn context(cancel: CancellationToken) -> (ToolContext, mpsc::UnboundedReceiver<AgentEvent>) {
        let (sink, events) = mpsc::unbounded_channel();
        (ToolContext::new("t1".into(), "ls".into(), cancel, sink), events)
    }

    /// A coding harness here in another folder than the place's own carries that folder as its
    /// target, so its actions are judged against its working directory; at the place's own
    /// folder it needs none.
    #[test]
    fn a_harness_in_another_folder_here_is_judged_at_that_folder() {
        let task = Arc::new(Mutex::new(None));
        let place = Place::local(Path::new("/site"), Arc::new(Node::this_computer()), task);
        let own = place.node_for(None).unwrap();
        assert_eq!((own.folder.as_str(), own.target), ("/site", None));
        let own = place.node_for(Some(&Focus { device: None, folder: "/site".into() })).unwrap();
        assert_eq!(own.target, None);
        let other = place.node_for(Some(&Focus { device: None, folder: "/elsewhere".into() })).unwrap();
        assert_eq!(other.folder, "/elsewhere");
        assert_eq!(other.target, Some(CallTarget { device: None, home: None, folder: "/elsewhere".into() }));
    }

    #[tokio::test]
    async fn a_device_tool_is_called_through_the_place_and_behaves_as_before() {
        let mut node = Node::this_computer();
        node.register(Arc::new(OnNode(Arc::new(Count))));
        let task = Arc::new(Mutex::new(Some(TaskId("t-1".into()))));
        let place = Place::local(Path::new("/site"), Arc::new(node), task);
        let mut tools = place.tools(&["ls".to_string(), "memory".to_string()]);
        tools.push(Arc::new(Remember));

        // The node declares the device's tool; Lucia's own is not on the node.
        let report = place.report();
        assert_eq!(report.tools.len(), 1);
        assert_eq!((report.tools[0].name.as_str(), report.tools[0].sequential), ("ls", true));
        assert_eq!(place.folder(), "/site");

        // The agent sees the same tool: definition, mode, and the fix-up of near-miss arguments.
        let ls = &tools[0];
        assert_eq!(ls.definition().description, "List a folder");
        assert_eq!(ls.execution_mode(), ExecutionMode::Sequential);
        assert_eq!(ls.prepare_arguments(json!({ "dir": "src" })), json!({ "path": "src" }));
        assert_eq!(tools[1].definition().name, "memory");

        // A call streams its partial output and returns the result with its details.
        let (ctx, mut events) = context(CancellationToken::new());
        let output = ls.execute(json!({ "path": "src" }), ctx).await.unwrap();
        assert_eq!((text_of(&output.content).as_str(), output.is_error), ("2 entries in src", false));
        assert_eq!(output.details, Some(json!({ "entries": 2 })));
        let Some(AgentEvent::ToolExecutionUpdate { call_id, partial, .. }) = events.recv().await else { panic!() };
        assert_eq!((call_id.as_str(), text_of(&partial.content).as_str()), ("t1", "reading"));

        // A failure is a result the model reads; the same model call id twice is two calls.
        let (ctx, _events) = context(CancellationToken::new());
        let failed = ls.execute(json!({ "path": "missing" }), ctx).await.unwrap();
        assert_eq!((text_of(&failed.content).as_str(), failed.is_error), ("no such folder", true));

        // Cancelling the run withdraws the call from the node, and the tool ends it.
        let cancel = CancellationToken::new();
        let (ctx, _events) = context(cancel.clone());
        let waiting = tokio::spawn({
            let ls = ls.clone();
            async move { ls.execute(json!({ "path": "slow" }), ctx).await.unwrap() }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(place.report().running.len(), 1);
        cancel.cancel();
        let stopped = waiting.await.unwrap();
        assert_eq!(text_of(&stopped.content), "stopped");
        assert!(place.report().running.is_empty());
    }
}
