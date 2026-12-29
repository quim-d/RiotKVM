//! Iconos propios de RiotKVM (trazo de 24x24, dibujados para esta app, no de un set genérico). Se rasterizan como
//! SVG en blanco y se tiñen con el color del tema al pintarlos.

use eframe::egui::{self, Color32, Rect};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    /// Garfio de abordaje: capturar.
    Capture,
    /// El garfio se suelta hacia arriba: soltar.
    Release,
    /// Mano que agarra: tomar el control al agente.
    Hand,
    /// Cabo roto: sin enlace.
    Broken,
    /// Dos teclas, una detrás de otra: combinaciones y teclas especiales.
    Keys,
    /// Hoja que baja al teclado: pegar texto.
    Paste,
    /// El loro del hombro: el agente.
    Agent,
    /// Timón: ajustes («cambiando rumbo»).
    Settings,
    /// El dongle con el rayo del flasheo: tools.
    Tools,
    /// Catalejo: vídeo / capturadora.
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
        }
    }

    fn path(self) -> &'static str {
        match self {
            Icon::Capture => "M12 2.5a1.6 1.6 0 1 0 0 3.2a1.6 1.6 0 1 0 0-3.2 M12 5.7V18 M9 9h6 M12 18c-3.6 0-6-2.2-6.4-5.4 M4.2 14.2l1.4-1.6 1.8 1.2 M12 18c3.6 0 6-2.2 6.4-5.4 M19.8 14.2l-1.4-1.6-1.8 1.2",
            Icon::Release => "M12 21.5a1.6 1.6 0 1 0 0-3.2a1.6 1.6 0 1 0 0 3.2 M12 18.3V8 M12 8c-3.4 0-5.6 1.8-6 4.6 M12 8c3.4 0 5.6 1.8 6 4.6 M8.5 5.5L12 2l3.5 3.5",
            Icon::Hand => "M8 12.5V5.5a1.5 1.5 0 0 1 3 0V11 M11 10.5V4a1.5 1.5 0 0 1 3 0v6.5 M14 10.5V5.5a1.5 1.5 0 0 1 3 0v8a7 7 0 0 1-7 7h-.5a5.5 5.5 0 0 1-4.4-2.2l-2.6-3.5a1.6 1.6 0 0 1 2.4-2.1L8 14.5",
            Icon::Broken => "M10.5 7.5L8 5a3 3 0 0 0-4.2 4.2l2.5 2.5 M13.5 16.5L16 19a3 3 0 0 0 4.2-4.2l-2.5-2.5 M8.5 15.5l1.5-1.5 M15.5 8.5L14 10 M3 21l3-3 M21 3l-3 3",
            Icon::Keys => "M9.5 6.5V5l1.8-1.8h7.4L20.5 5v7.4l-1.8 1.8h-2.2 M3.5 10.6l1.8-1.8h7.4l1.8 1.8v7.6l-1.8 1.8H5.3l-1.8-1.8z M5.3 8.8v9.4h7.4V8.8 M7.4 15.2h3.2",
            Icon::Paste => "M6 2.5h8l4 4V12 M14 2.5v4h4 M6 2.5V12 M9 7h3 M9 9.8h6 M12 13v6 M9.3 16.3L12 19l2.7-2.7 M3.5 21.5h17",
            Icon::Agent => "M15 4.5a5 5 0 0 0-6.5 4.8v2.2L5 20h5.5a6.5 6.5 0 0 0 6.5-6.5V9 M15 4.5c2.6.3 4.5 2 4.5 4.3L17 10 M13.6 8.2h.01 M8.5 14.5c1.5.3 3-.2 4-1.5",
            Icon::Settings => "M12 5a7 7 0 1 0 0 14a7 7 0 1 0 0-14 M12 10a2 2 0 1 0 0 4a2 2 0 1 0 0-4 M12 2v8 M12 14v8 M2 12h8 M14 12h8 M4.9 4.9l5.7 5.7 M13.4 13.4l5.7 5.7 M19.1 4.9l-5.7 5.7 M10.6 13.4l-5.7 5.7",
            Icon::Tools => "M8 3h8v4H8z M6.5 7h11v14h-11z M10 4.5v1 M14 4.5v1 M12.8 10l-2.6 4h3.6l-2.6 4",
            Icon::Video => "M3 16.5l11-6.4 2.2 3.8-11 6.4z M14 10.1l4.3-2.5 2.2 3.8-4.3 2.5 M8 18.2L6.5 22 M9.5 17.3L11 21",
            Icon::Mouse => "M12 2.5c-3.3 0-6 2.7-6 6v7c0 3.3 2.7 6 6 6s6-2.7 6-6v-7c0-3.3-2.7-6-6-6z M12 2.5V9 M6 9h12 M12 5v1.5",
            Icon::Abs => "M12 3v5 M12 16v5 M3 12h5 M16 12h5 M12 11v2 M11 12h2",
            Icon::Rel => "M12 4v16 M4 12h16 M9.5 6.5L12 4l2.5 2.5 M9.5 17.5L12 20l2.5-2.5 M6.5 9.5L4 12l2.5 2.5 M17.5 9.5L20 12l-2.5 2.5",
            Icon::Terminal => "M12 2.8a9.2 9.2 0 1 0 0 18.4a9.2 9.2 0 1 0 0-18.4 M12 5.6a6.4 6.4 0 1 0 0 12.8a6.4 6.4 0 1 0 0-12.8 M12 4.2v.01 M12 19.8v.01 M4.2 12h.01 M19.8 12h.01 M9 10l2.2 2-2.2 2 M12.6 14.2h2.6",
            Icon::Close => "M6 6l12 12 M18 6L6 18",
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
}

/// Pinta el logo en una fila, del tamaño y color dados.
pub fn brand(ui: &mut egui::Ui, b: Brand, size: f32, color: Color32) -> egui::Response {
    let (uri, bytes): (&str, &'static [u8]) = match b {
        Brand::Claude => ("bytes://riotkvm-brand-claude.svg", include_bytes!("../assets/logos/claude.svg")),
        Brand::OpenAi => ("bytes://riotkvm-brand-openai.svg", include_bytes!("../assets/logos/openai.svg")),
        Brand::Ollama => ("bytes://riotkvm-brand-ollama.svg", include_bytes!("../assets/logos/ollama.svg")),
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    // los logos llenan su caja: un poco más pequeños que los iconos de trazo para que pesen lo mismo
    egui::Image::from_bytes(uri, bytes).tint(color).paint_at(ui, rect.shrink(size * 0.08));
    resp
}

