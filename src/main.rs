use aizome_tailscale::app::App;
use aizome_tailscale::tailscale::Client;

fn main() {
    aizome_kit::run(App::new(Client::default()));
}
