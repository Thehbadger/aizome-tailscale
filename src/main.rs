use sukumo_tailscale::app::App;
use sukumo_tailscale::tailscale::Client;

fn main() {
    aizome_kit::run(App::new(Client::default()));
}
