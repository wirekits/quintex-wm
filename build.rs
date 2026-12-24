//! Рисует значок программы и вшивает его в exe вместе со сведениями о версии.

use std::path::PathBuf;

use resvg::tiny_skia::*;
use resvg::usvg;

/// Сторона сетки у значков Tabler.
const GRID: f32 = 24.0;
const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// Контуры из SVG в его собственной сетке.
fn contours(tree: &usvg::Tree) -> Vec<Path> {
    fn walk(group: &usvg::Group, out: &mut Vec<Path>) {
        for node in group.children() {
            match node {
                usvg::Node::Group(g) => walk(g, out),
                usvg::Node::Path(p) => {
                    if p.fill().is_some() {
                        out.push(p.data().clone());
                    }
                    // Линию превращаем в залитый контур: рисовать его проще.
                    if let Some(s) = p.stroke() {
                        out.extend(p.data().stroke(&s.to_tiny_skia(), 8.0));
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(tree.root(), &mut out);
    out
}

fn read(file: &std::path::Path) -> Path {
    let svg = std::fs::read_to_string(file).unwrap();
    let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).unwrap();
    let mut all = PathBuilder::new();
    contours(&tree).iter().for_each(|p| all.push_path(p));
    all.finish().unwrap_or_else(|| panic!("{file:?}: пустой значок"))
}

/// Все значки одной таблицей: номер команды и её точки.
fn table(dir: &str) -> String {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    let mut s = String::from("pub const ICONS: &[(&str, &[f32])] = &[\n");
    for file in files {
        s += &format!("    ({:?}, &[", file.file_stem().unwrap().to_str().unwrap());
        for step in read(&file).segments() {
            let (n, p): (u8, Vec<Point>) = match step {
                PathSegment::MoveTo(p) => (0, vec![p]),
                PathSegment::LineTo(p) => (1, vec![p]),
                PathSegment::QuadTo(a, p) => (2, vec![a, p]),
                PathSegment::CubicTo(a, b, p) => (3, vec![a, b, p]),
                PathSegment::Close => (4, vec![]),
            };
            s += &format!("{n}.0,");
            p.iter().for_each(|p| s += &format!("{:.3},{:.3},", p.x, p.y));
        }
        s += "]),\n";
    }
    s + "];\n"
}

/// Тот же контур кодом: программа красит его в цвет темы.
fn source(path: &Path) -> String {
    let mut s = format!("pub const GRID: f32 = {GRID:?};\n\npub fn path() -> Option<Path> {{\n    let mut b = PathBuilder::new();\n");
    for step in path.segments() {
        s += &match step {
            PathSegment::MoveTo(p) => format!("    b.move_to({:?}, {:?});\n", p.x, p.y),
            PathSegment::LineTo(p) => format!("    b.line_to({:?}, {:?});\n", p.x, p.y),
            PathSegment::QuadTo(a, p) => format!("    b.quad_to({:?}, {:?}, {:?}, {:?});\n", a.x, a.y, p.x, p.y),
            PathSegment::CubicTo(a, c, p) => {
                format!("    b.cubic_to({:?}, {:?}, {:?}, {:?}, {:?}, {:?});\n", a.x, a.y, c.x, c.y, p.x, p.y)
            }
            PathSegment::Close => "    b.close();\n".into(),
        };
    }
    s + "    b.finish()\n}\n"
}

/// Белый знак на чёрной плитке.
fn picture(logo: &Path, size: u32) -> Pixmap {
    let mut pm = Pixmap::new(size, size).unwrap();
    let s = size as f32;
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color_rgba8(14, 14, 17, 255);
    let (r, k) = (s * 0.23, s * 0.23 * 0.5523);
    let mut b = PathBuilder::new();
    b.move_to(r, 0.0);
    b.line_to(s - r, 0.0);
    b.cubic_to(s - r + k, 0.0, s, r - k, s, r);
    b.line_to(s, s - r);
    b.cubic_to(s, s - r + k, s - r + k, s, s - r, s);
    b.line_to(r, s);
    b.cubic_to(r - k, s, 0.0, s - r + k, 0.0, s - r);
    b.line_to(0.0, r);
    b.cubic_to(0.0, r - k, r - k, 0.0, r, 0.0);
    b.close();
    pm.fill_path(&b.finish().unwrap(), &paint, FillRule::Winding, Transform::identity(), None);
    // В мелком значке знак крупнее, иначе не читается.
    let part = if size <= 24 { 1.0 } else { 0.86 };
    let zoom = s * part / GRID;
    let edge = s * (1.0 - part) / 2.0;
    paint.set_color_rgba8(255, 255, 255, 255);
    pm.fill_path(logo, &paint, FillRule::Winding, Transform::from_row(zoom, 0.0, 0.0, zoom, edge, edge), None);
    pm
}

/// Внутренность ICO: мелкие размеры как BMP, 256 как PNG — так их понимают все места Windows.
fn entry(logo: &Path, size: u32) -> Vec<u8> {
    let pm = picture(logo, size);
    if size == 256 {
        return pm.encode_png().unwrap();
    }
    let mut v = Vec::new();
    v.extend(40u32.to_le_bytes());
    v.extend(size.to_le_bytes());
    v.extend((size * 2).to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(32u16.to_le_bytes());
    v.extend([0u8; 24]);
    for y in (0..size).rev() {
        for x in 0..size {
            let c = pm.pixel(x, y).unwrap().demultiply();
            v.extend([c.blue(), c.green(), c.red(), c.alpha()]);
        }
    }
    v.resize(v.len() + (size.div_ceil(32) * 4 * size) as usize, 0);
    v
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/logo.svg");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    println!("cargo:rerun-if-changed=assets/icons");
    std::fs::write(out.join("icons.rs"), table("assets/icons")).unwrap();
    let logo = read(std::path::Path::new("assets/logo.svg"));
    std::fs::write(out.join("logo.rs"), source(&logo)).unwrap();

    let images: Vec<Vec<u8>> = SIZES.iter().map(|&s| entry(&logo, s)).collect();
    let mut ico: Vec<u8> = Vec::new();
    for n in [0u16, 1, SIZES.len() as u16] {
        ico.extend(n.to_le_bytes());
    }
    let mut offset = 6 + 16 * SIZES.len();
    for (&size, image) in SIZES.iter().zip(&images) {
        // 256 записывается нулём.
        ico.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        ico.extend((image.len() as u32).to_le_bytes());
        ico.extend((offset as u32).to_le_bytes());
        offset += image.len();
    }
    images.iter().for_each(|i| ico.extend(i));
    std::fs::write(out.join("quintex.ico"), ico).unwrap();

    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let numbers = format!("{},0", version.replace('.', ","));
    let icon = out.join("quintex.ico").display().to_string().replace('\\', "/");
    let rc = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "FileDescription", "Quintex WM"
      VALUE "ProductName", "Quintex WM"
      VALUE "InternalName", "quintex"
      VALUE "OriginalFilename", "quintex.exe"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    // Куча Windows 10 нового образца: освобождённую память отдаёт системе, а не держит про запас.
    let manifest = out.join("quintex.manifest");
    std::fs::write(&manifest, r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <heapType xmlns="http://schemas.microsoft.com/SMI/2020/WindowsSettings">SegmentHeap</heapType>
    </windowsSettings>
  </application>
</assembly>
"#).unwrap();
    // 1 — сам exe, 24 — вид «манифест».
    let rc = format!("{rc}1 24 \"{}\"\n", manifest.display().to_string().replace('\\', "/"));
    let file = out.join("quintex.rc");
    std::fs::write(&file, rc).unwrap();
    embed_resource::compile(file, embed_resource::NONE).manifest_optional().unwrap();
}
