use aizome_kit::column;
use aizome_kit::prelude::*;

#[derive(Default)]
struct App;

#[derive(Clone, Debug)]
enum Msg {}

impl Program for App {
    type Msg = Msg;

    fn info(&self) -> AppInfo {
        AppInfo::new(
            "dev.hbadger.SukumoTailscale",
            "Tailscale",
            "Control Tailscale",
        )
    }

    fn launched(&mut self, cx: &mut Cx<Msg>) {
        cx.open_window(WindowSpec::new("Tailscale").size(420.0, 240.0));
    }

    fn update(&mut self, msg: Msg, _cx: &mut Cx<Msg>) {
        match msg {}
    }

    fn view(&self, _window: WindowKey) -> Element<Msg> {
        column![text("Hello from Sukumo")].padding(16.0).into()
    }
}

fn main() {
    aizome_kit::run(App);
}
