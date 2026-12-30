//! Iconos propios de RiotKVM (trazo de 24x24, dibujados para esta app, no de un set genérico). Se rasterizan como
//! SVG en blanco y se tiñen con el color del tema al pintarlos.

use eframe::egui::{self, Color32, Rect};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    /// Esquinas de encuadre con el puntero dentro: capturar (teclado y ratón van al servidor).
    Capture,
    /// Las esquinas con una flecha que sale: soltar.
    Release,
    /// Mano que agarra: tomar el control al agente.
    Hand,
    /// Cabo roto: sin enlace.
    Broken,
    /// Teclado con su barra espaciadora: combinaciones y teclas especiales.
    Keys,
    /// Hoja que baja al teclado: pegar texto.
    Paste,
    /// El loro del hombro: el agente.
    Agent,
    /// Timón: ajustes («cambiando rumbo»).
    Settings,
    /// El dongle con el rayo del flasheo: tools.
    Tools,
    /// Pantalla con «play»: vídeo / capturadora.
    Video,
    /// Ratón.
    Mouse,
    /// Mira: ratón absoluto.
    Abs,
    /// Cuatro flechas de movimiento: ratón relativo.
    Rel,
    /// Ojo de buey con el prompt dentro: el terminal.
    Terminal,
    Close,
    Skull,
    /// Dos unidades de rack: el servidor (Ajustes).
    Server,
    /// Círculo mitad y mitad: apariencia (tema).
    Look,
    /// Bombilla: la luz del dongle.
    Light,
    /// Globo: idioma.
    Lang,
    /// «i» en un círculo: información y versiones.
    Info,
    /// Flecha en círculo: volver a buscar / reintentar.
    Refresh,
    /// Parche en el ojo: modo privado (el agente no ve).
    Private,
}

impl Icon {
    fn name(self) -> &'static str {
        match self {
            Icon::Capture => "capture",
            Icon::Release => "release",
            Icon::Hand => "hand",
            Icon::Broken => "broken",
            Icon::Keys => "keys",
            Icon::Paste => "paste",
            Icon::Agent => "agent",
            Icon::Settings => "settings",
            Icon::Tools => "tools",
            Icon::Video => "video",
            Icon::Mouse => "mouse",
            Icon::Abs => "abs",
            Icon::Rel => "rel",
            Icon::Terminal => "terminal",
            Icon::Close => "close",
            Icon::Skull => "skull",
            Icon::Server => "server",
            Icon::Look => "look",
            Icon::Light => "light",
            Icon::Lang => "lang",
            Icon::Info => "info",
            Icon::Refresh => "refresh",
            Icon::Private => "private",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Icon::Capture => "M4 8.5V5.5a1.5 1.5 0 0 1 1.5-1.5h3 M15.5 4h3A1.5 1.5 0 0 1 20 5.5v3 M20 15.5v3a1.5 1.5 0 0 1-1.5 1.5h-3 M8.5 20h-3A1.5 1.5 0 0 1 4 18.5v-3 M9 8.5l7.5 3-3.1 1.1-1.1 3.1z",
            Icon::Release => "M4 8.5V5.5a1.5 1.5 0 0 1 1.5-1.5h3 M20 15.5v3a1.5 1.5 0 0 1-1.5 1.5h-3 M8.5 20h-3A1.5 1.5 0 0 1 4 18.5v-3 M10.5 13.5L20 4 M14.5 4H20v5.5",
            Icon::Hand => "M8 12.5V5.5a1.5 1.5 0 0 1 3 0V11 M11 10.5V4a1.5 1.5 0 0 1 3 0v6.5 M14 10.5V5.5a1.5 1.5 0 0 1 3 0v8a7 7 0 0 1-7 7h-.5a5.5 5.5 0 0 1-4.4-2.2l-2.6-3.5a1.6 1.6 0 0 1 2.4-2.1L8 14.5",
            Icon::Broken => "M10.5 7.5L8 5a3 3 0 0 0-4.2 4.2l2.5 2.5 M13.5 16.5L16 19a3 3 0 0 0 4.2-4.2l-2.5-2.5 M8.5 15.5l1.5-1.5 M15.5 8.5L14 10 M3 21l3-3 M21 3l-3 3",
            Icon::Keys => "M4 6.5h16a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2z M6 10h.01 M9 10h.01 M12 10h.01 M15 10h.01 M18 10h.01 M8 14h8",
            Icon::Paste => "M6 2.5h8l4 4V12 M14 2.5v4h4 M6 2.5V12 M9 7h3 M9 9.8h6 M12 13v6 M9.3 16.3L12 19l2.7-2.7 M3.5 21.5h17",
            Icon::Agent => "M15 4.5a5 5 0 0 0-6.5 4.8v2.2L5 20h5.5a6.5 6.5 0 0 0 6.5-6.5V9 M15 4.5c2.6.3 4.5 2 4.5 4.3L17 10 M13.6 8.2h.01 M8.5 14.5c1.5.3 3-.2 4-1.5",
            Icon::Settings => "M12 5a7 7 0 1 0 0 14a7 7 0 1 0 0-14 M12 10a2 2 0 1 0 0 4a2 2 0 1 0 0-4 M12 2v8 M12 14v8 M2 12h8 M14 12h8 M4.9 4.9l5.7 5.7 M13.4 13.4l5.7 5.7 M19.1 4.9l-5.7 5.7 M10.6 13.4l-5.7 5.7",
            Icon::Tools => "M8 3h8v4H8z M6.5 7h11v14h-11z M10 4.5v1 M14 4.5v1 M12.8 10l-2.6 4h3.6l-2.6 4",
            Icon::Video => "M3.5 4.5h17A1.5 1.5 0 0 1 22 6v10a1.5 1.5 0 0 1-1.5 1.5h-17A1.5 1.5 0 0 1 2 16V6a1.5 1.5 0 0 1 1.5-1.5z M8.5 21h7 M12 17.5V21 M10.2 8.2l4.6 2.8-4.6 2.8z",
            Icon::Mouse => "M12 2.5c-3.3 0-6 2.7-6 6v7c0 3.3 2.7 6 6 6s6-2.7 6-6v-7c0-3.3-2.7-6-6-6z M12 2.5V9 M6 9h12 M12 5v1.5",
            Icon::Abs => "M12 3v5 M12 16v5 M3 12h5 M16 12h5 M12 11v2 M11 12h2",
            Icon::Rel => "M12 4v16 M4 12h16 M9.5 6.5L12 4l2.5 2.5 M9.5 17.5L12 20l2.5-2.5 M6.5 9.5L4 12l2.5 2.5 M17.5 9.5L20 12l-2.5 2.5",
            Icon::Terminal => "M12 2.8a9.2 9.2 0 1 0 0 18.4a9.2 9.2 0 1 0 0-18.4 M12 5.6a6.4 6.4 0 1 0 0 12.8a6.4 6.4 0 1 0 0-12.8 M12 4.2v.01 M12 19.8v.01 M4.2 12h.01 M19.8 12h.01 M9 10l2.2 2-2.2 2 M12.6 14.2h2.6",
            Icon::Close => "M6 6l12 12 M18 6L6 18",
            Icon::Server => "M5 3.5h14a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1v-5a1 1 0 0 1 1-1z M5 13.5h14a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1v-5a1 1 0 0 1 1-1z M7.5 7h.01 M7.5 17h.01 M11 7h5.5 M11 17h5.5",
            Icon::Look => "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18 M12 3v18 M12 7h5.5 M12 10.3h7.8 M12 13.7h7.8 M12 17h5.5",
            Icon::Light => "M9.2 18h5.6 M10.2 21h3.6 M12 2.8a6.2 6.2 0 0 0-3.7 11.2c.8.6 1.2 1.4 1.2 2.3v.2h5v-.2c0-.9.4-1.7 1.2-2.3A6.2 6.2 0 0 0 12 2.8z",
            Icon::Lang => "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18 M3.3 9.5h17.4 M3.3 14.5h17.4 M12 3c-2.4 2.6-3.6 5.6-3.6 9s1.2 6.4 3.6 9 M12 3c2.4 2.6 3.6 5.6 3.6 9s-1.2 6.4-3.6 9",
            Icon::Info => "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18 M12 11v5.5 M12 7.6v.01",
            Icon::Refresh => "M19.5 12a7.5 7.5 0 1 1-2.2-5.3 M19.5 4v4.5H15",
            Icon::Private => "M3 7l18 7 M5 7.8l6 2.3v3.4a3 3 0 0 1-6 0z M16.5 15.2a1.7 1.7 0 1 0 0 3.4a1.7 1.7 0 1 0 0-3.4",
            Icon::Skull => "M5 11a7 7 0 1 1 14 0v3l-2 1v3H7v-3l-2-1z M10 18v-2 M12 18v-2 M14 18v-2",
        }
    }
}

/// Pinta el icono centrado en `rect`, del color dado.
pub fn paint(ui: &egui::Ui, icon: Icon, rect: Rect, color: Color32) {
    let svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' width='48' height='48' fill='none' stroke='white' stroke-width='1.8' stroke-linecap='round' stroke-linejoin='round'><path d='{}'/></svg>",
        icon.path()
    );
    egui::Image::from_bytes(format!("bytes://riotkvm-icon-{}.svg", icon.name()), svg.into_bytes()).tint(color).paint_at(ui, rect);
}

/// Reserva sitio y pinta el icono (en una fila).
pub fn show(ui: &mut egui::Ui, icon: Icon, size: f32, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint(ui, icon, rect, color);
    resp
}

/// Logos de los agentes del terminal (monocromos, de Simple Icons), teñidos con el color de tinta: en blanco y negro.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Brand {
    Claude,
    OpenAi,
    Ollama,
    Windows,
    Apple,
    Linux,
    Wayland,
    X11,
}

impl Brand {
    fn src(self) -> (&'static str, &'static [u8]) {
        match self {
            Brand::Claude => ("bytes://riotkvm-brand-claude.svg", include_bytes!("../assets/logos/claude.svg")),
            Brand::OpenAi => ("bytes://riotkvm-brand-openai.svg", include_bytes!("../assets/logos/openai.svg")),
            Brand::Ollama => ("bytes://riotkvm-brand-ollama.svg", include_bytes!("../assets/logos/ollama.svg")),
            Brand::Windows => ("bytes://riotkvm-brand-windows.svg", include_bytes!("../assets/logos/windows.svg")),
            Brand::Apple => ("bytes://riotkvm-brand-apple.svg", include_bytes!("../assets/logos/apple.svg")),
            Brand::Linux => ("bytes://riotkvm-brand-linux.svg", include_bytes!("../assets/logos/linux.svg")),
            Brand::Wayland => ("bytes://riotkvm-brand-wayland.svg", include_bytes!("../assets/logos/wayland.svg")),
            Brand::X11 => ("bytes://riotkvm-brand-x11.svg", include_bytes!("../assets/logos/x11.svg")),
        }
    }
}

/// Pinta el logo dentro de `rect`, teñido.
pub fn paint_brand(ui: &egui::Ui, b: Brand, rect: Rect, color: Color32) {
    let (uri, bytes) = b.src();
    egui::Image::from_bytes(uri, bytes).tint(color).paint_at(ui, rect);
}

/// Marca del sistema del servidor: Windows, la manzana, o el pingüino con la insignia de X11 o de Wayland en la
/// esquina (círculo del color de la marca, logo en el color de fondo y un aro del fondo que la separa del pingüino).
pub fn paint_os(ui: &egui::Ui, os: riotkvm_core::session::TargetOs, rect: Rect, color: Color32, bg: Color32) {
    use riotkvm_core::session::TargetOs;
    let badge = match os {
        TargetOs::Windows => return paint_brand(ui, Brand::Windows, rect.shrink(rect.width() * 0.08), color),
        TargetOs::Macos => return paint_brand(ui, Brand::Apple, rect, color),
        TargetOs::LinuxX11 => Brand::X11,
        TargetOs::LinuxWayland => Brand::Wayland,
    };
    let s = rect.width();
    paint_brand(ui, Brand::Linux, Rect::from_min_size(rect.min - egui::vec2(s * 0.12, s * 0.04), egui::Vec2::splat(s * 0.92)), color);
    let c = rect.min + egui::vec2(s * 0.78, s * 0.80);
    let r = s * 0.33;
    let p = ui.painter();
    p.circle_filled(c, r + s * 0.07, bg);
    p.circle_filled(c, r, color);
    paint_brand(ui, badge, Rect::from_center_size(c, egui::Vec2::splat(r * 1.3)), bg);
}

/// Pinta el logo en una fila, del tamaño y color dados.
pub fn brand(ui: &mut egui::Ui, b: Brand, size: f32, color: Color32) -> egui::Response {
    let (uri, bytes) = b.src();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    // los logos llenan su caja: un poco más pequeños que los iconos de trazo para que pesen lo mismo
    egui::Image::from_bytes(uri, bytes).tint(color).paint_at(ui, rect.shrink(size * 0.08));
    resp
}

