//! Общее для всего, что показывает окна чужих программ не на их месте: спрятать настоящее окно,
//! поставить на сцену его живую копию, подвинуть её и согнуть.

use std::ffi::c_void;
use std::io::Write;
use std::sync::{Mutex, PoisonError};

use windows::core::{w, Error, IUnknown, Interface, Result, GUID, HRESULT, PCSTR, PCWSTR};
use windows::Foundation::Numerics::Matrix4x4;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{D3D11CreateDevice, ID3D11Device, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION};
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL};
use windows::Win32::System::Com::{CoCreateInstance, IServiceProvider, CLSCTX_LOCAL_SERVER};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::draw::Area;
use crate::preset;

/// Метка на спрятанном окне: по ней его находит сторож, если мы упадём на полпути.
/// У проверок она своя: рядом работает настоящий Quintex, и `recover` не должен трогать его окна.
pub const MARK: PCWSTR = if cfg!(test) { w!("QuintexFlightTest") } else { w!("QuintexFlight") };
/// Меньшие окна вылетать не стоят.
pub const SMALLEST: (f32, f32) = (160.0, 90.0);

/// Дневник для поиска неполадок: пишется, только если файл уже создан рукой.
pub fn note(line: impl FnOnce() -> String) {
    if cfg!(test) {
        return println!("  {}", line());
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(preset::data_dir().join("flights.log")) {
        let _ = writeln!(f, "{}", line());
    }
}

pub fn window(hwnd: isize) -> HWND {
    HWND(hwnd as *mut c_void)
}

/// Окно спрятали мы сами, а не другой рабочий стол.
pub fn holds(hwnd: HWND) -> bool {
    !unsafe { GetPropW(hwnd, MARK) }.is_invalid()
}

/// Что записано в метке. Полёты пишут 1.
const SPREAD: usize = 2;
const RETURNED: usize = 3;

/// Кто держит окно.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Holder {
    Nobody,
    Flight,
    /// Окно в обзоре.
    Overview,
    /// Обзор только что развернул окно и поставил на место: показывать его появление ещё раз незачем.
    Returned,
}

pub fn holder(hwnd: HWND) -> Holder {
    match unsafe { GetPropW(hwnd, MARK) }.0 as usize {
        0 => Holder::Nobody,
        SPREAD => Holder::Overview,
        RETURNED => Holder::Returned,
        _ => Holder::Flight,
    }
}

/// Обзор берёт окно себе. false — окно с правами администратора, трогать его нельзя.
pub fn claim(hwnd: HWND, returned: bool) -> bool {
    unsafe { SetPropW(hwnd, MARK, HANDLE((if returned { RETURNED } else { SPREAD }) as *mut c_void)) }.is_ok()
}

/// Обзор отпускает окно. Чужую метку не трогаем: окно уже могло улететь в док.
pub fn disclaim(hwnd: HWND) {
    if matches!(holder(hwnd), Holder::Overview | Holder::Returned) {
        let _ = unsafe { RemovePropW(hwnd, MARK) };
    }
}

/// Показывает окна, которые остались спрятанными после сбоя.
pub fn recover() {
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
        // `list` — указатель на Vec ниже, живёт весь вызов EnumWindows.
        if holds(hwnd) {
            (*(list.0 as *mut Vec<isize>)).push(hwnd.0 as isize);
        }
        TRUE
    }
    let mut lost: Vec<isize> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut lost as *mut Vec<isize> as isize));
        if lost.is_empty() {
            return;
        }
        let shell = Shell::connect();
        for h in lost {
            if let Ok(s) = &shell {
                let _ = s.cloak(window(h), false);
            }
            still(window(h), false);
            let _ = RemovePropW(window(h), MARK);
        }
    }
}

/// Список окон, который ведёт оболочка Windows. Она умеет прятать чужие окна, нам самим это не позволено.
pub struct Shell(IUnknown);

impl Shell {
    pub const IMMERSIVE: GUID = GUID::from_u128(0xC2F03A33_21F5_47FA_B4BB_156362A2F239);
    pub const VIEWS: GUID = GUID::from_u128(0x1841C6D7_4F9D_42C0_AF41_8747538F10E5);

    pub unsafe fn connect() -> Result<Self> {
        type Query = unsafe extern "system" fn(*mut c_void, *const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
        let shell: IServiceProvider = CoCreateInstance(&Self::IMMERSIVE, None, CLSCTX_LOCAL_SERVER)?;
        let query: Query = std::mem::transmute(method(shell.as_raw(), 3));
        let mut views = std::ptr::null_mut();
        query(shell.as_raw(), &Self::VIEWS, &Self::VIEWS, &mut views).ok()?;
        if views.is_null() { Err(Error::from(E_NOINTERFACE)) } else { Ok(Self(IUnknown::from_raw(views))) }
    }

    pub unsafe fn cloak(&self, hwnd: HWND, on: bool) -> Result<()> {
        type Find = unsafe extern "system" fn(*mut c_void, HWND, *mut *mut c_void) -> HRESULT;
        type Cloak = unsafe extern "system" fn(*mut c_void, u32, i32) -> HRESULT;
        // IApplicationViewCollection::GetViewForHwnd.
        let find: Find = std::mem::transmute(method(self.0.as_raw(), 6));
        let mut view = std::ptr::null_mut();
        find(self.0.as_raw(), hwnd, &mut view).ok()?;
        if view.is_null() {
            return Err(Error::from(E_FAIL));
        }
        let view = IUnknown::from_raw(view);
        // IApplicationView::SetCloak.
        let cloak: Cloak = std::mem::transmute(method(view.as_raw(), 12));
        cloak(view.as_raw(), 1, if on { 2 } else { 0 }).ok()
    }
}

/// Функция номер `index` из таблицы COM-объекта.
pub unsafe fn method(object: *mut c_void, index: usize) -> *const c_void {
    *(*(object as *mut *const *const c_void)).add(index)
}

/// Не описанная в документации функция dwmapi: живая копия окна как часть нашей сцены.
pub type Copy = unsafe extern "system" fn(HWND, HWND, u32, *const DWM_THUMBNAIL_PROPERTIES, *mut c_void, *mut *mut c_void, *mut isize) -> HRESULT;

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, w, l)
}

/// Прозрачное окно во все экраны, на котором летают копии. Клики проходят сквозь него.
pub struct Stage {
    pub hwnd: HWND,
    pub device: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    pub root: IDCompositionVisual2,
    copy: Copy,
    /// Левый верхний угол; None — сцена спрятана.
    corner: Option<(i32, i32)>,
    /// Стоит среди обычных окон, а не поверх всех.
    low: bool,
}

/// Наша ли это панель.
unsafe fn panel(hwnd: HWND) -> bool {
    let mut class = [0u16; 32];
    let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    pid == std::process::id() && String::from_utf16_lossy(&class[..n]) == crate::window::CLASS
}

/// Самая нижняя из панелей, что держатся поверх всех окон. Порядок между ними бывает любой: остров может
/// лежать и под доком.
unsafe fn lowest_panel() -> Option<HWND> {
    std::iter::successors(GetTopWindow(None).ok(), |h| GetWindow(*h, GW_HWNDNEXT).ok())
        // Порядок окон меняется прямо во время обхода: по кругу не ходим.
        .take(4000)
        .take_while(|h| GetWindowLongW(*h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0)
        .filter(|h| panel(*h))
        .last()
}

/// Одно устройство видеокарты на все сцены: каждое лишнее — это десятки мегабайт и полтора десятка потоков драйвера.
fn gpu() -> Result<ID3D11Device> {
    struct Held(ID3D11Device);
    // Устройство D3D11 можно звать из любого потока, а общий контекст защищён замком самого Direct3D.
    unsafe impl Send for Held {}
    static SHARED: Mutex<Option<Held>> = Mutex::new(None);
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    // После сброса видеокарты старое устройство мертво: заводим новое.
    if let Some(Held(device)) = shared.as_ref().filter(|held| unsafe { held.0.GetDeviceRemovedReason() }.is_ok()) {
        return Ok(device.clone());
    }
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, None, D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))?;
        // Картинки в сцены кладут из разных потоков.
        let _ = context.ok_or(Error::from(E_FAIL))?.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
    }
    let device: ID3D11Device = device.ok_or(Error::from(E_FAIL))?;
    *shared = Some(Held(device.clone()));
    Ok(device)
}

impl Stage {
    pub unsafe fn new() -> Result<Self> {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: w!("QuintexStage"), ..Default::default() };
        RegisterClassW(&class);
        let style = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(style, class.lpszClassName, w!(""), WS_POPUP, 0, 0, 1, 1, None, None, instance, None)?;
        still(hwnd, true);
        let dxgi: IDXGIDevice = gpu()?.cast()?;
        let device: IDCompositionDesktopDevice = DCompositionCreateDevice3(&dxgi)?;
        let target = device.CreateTargetForHwnd(hwnd, true)?;
        let root = device.CreateVisual()?;
        target.SetRoot(&root)?;
        // DwmpCreateSharedThumbnailVisual, у неё есть только номер.
        let copy = GetProcAddress(LoadLibraryW(w!("dwmapi.dll"))?, PCSTR(147 as *const u8)).ok_or(Error::from(E_NOINTERFACE))?;
        Ok(Self { hwnd, device, _target: target, root, copy: std::mem::transmute(copy), corner: None, low: false })
    }

    /// Поверх окон программ, но под всеми нашими панелями: копии не накрывают ни остров, ни док.
    /// `under` — чужое окно, под которым стоять; док или 0 значат «под панелями».
    pub unsafe fn raise(&mut self, under: isize) -> Result<()> {
        let given = Some(window(under)).filter(|h| under != 0 && IsWindow(*h).as_bool());
        let after = given.filter(|h| !panel(*h)).or_else(|| lowest_panel()).or(given);
        self.put(after.unwrap_or(HWND_TOPMOST))
    }

    /// Сразу над окном `hwnd`: всё, что лежало поверх него, останется и поверх копии. Если сцена и так выше, не двигается.
    pub unsafe fn over(&mut self, hwnd: HWND) -> Result<()> {
        let next = |h: HWND| GetWindow(h, GW_HWNDPREV).ok();
        // Перебор долгий, поэтому только если сцена уже чем-то занята.
        if self.corner.is_some() && std::iter::successors(Some(hwnd), |h| next(*h)).any(|h| h == self.hwnd) {
            return Ok(());
        }
        let top = |h: HWND| GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
        let after = match next(hwnd).and_then(|h| if h == self.hwnd { next(h) } else { Some(h) }) {
            Some(h) if top(h) && !top(hwnd) => HWND_NOTOPMOST,
            Some(h) => h,
            None => HWND_TOPMOST,
        };
        if self.put(after).is_ok() && next(hwnd) == Some(self.hwnd) {
            self.low = after != HWND_TOPMOST;
            return Ok(());
        }
        // Под окно с правами администратора встать не дадут.
        self.raise(0)
    }

    unsafe fn put(&mut self, after: HWND) -> Result<()> {
        let of = |i| GetSystemMetrics(i);
        let mut at = (of(SM_XVIRTUALSCREEN), of(SM_YVIRTUALSCREEN), of(SM_CXVIRTUALSCREEN), of(SM_CYVIRTUALSCREEN));
        if cfg!(test) {
            // Проверки не должны быть видны на экране.
            at = (-5000, 0, 1920, 1080);
        }
        if std::mem::take(&mut self.low) {
            SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE)?;
        }
        SetWindowPos(self.hwnd, after, at.0, at.1, at.2, at.3, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
        self.root.SetOffsetX2(-at.0 as f32)?;
        self.root.SetOffsetY2(-at.1 as f32)?;
        self.corner = Some((at.0, at.1));
        Ok(())
    }

    pub unsafe fn lower(&mut self) {
        if self.corner.take().is_some() {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Собственные анимации Windows у этого окна выключены.
pub fn still(hwnd: HWND, on: bool) {
    let value = on as u32;
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, (&value as *const u32).cast(), 4);
    }
}

/// Точка на экране или внутри окна.
pub type Point = (f32, f32);

/// Клетка копии: её левый верхний и правый нижний углы в долях окна.
pub struct Cell {
    visual: IDCompositionVisual3,
    id: isize,
    from: Point,
    to: Point,
}

/// Копия окна на сцене.
pub struct Double {
    pub group: IDCompositionVisual3,
    pub cells: Vec<Cell>,
    pub size: (f32, f32),
}

impl Double {
    pub unsafe fn new(stage: &Stage, hwnd: HWND, size: (f32, f32), (columns, rows): (usize, usize)) -> Result<Self> {
        let properties = Self::properties(size);
        let group = stage.device.CreateVisual()?;
        // Прозрачность ложится на копию целиком, а не на каждую клетку: иначе стыки были бы видны.
        group.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
        let mut double = Self { group: group.cast()?, cells: Vec::with_capacity(columns * rows), size };
        for i in 0..columns * rows {
            let (mut raw, mut id) = (std::ptr::null_mut(), 0);
            (stage.copy)(stage.hwnd, hwnd, 2, &properties, stage.device.as_raw(), &mut raw, &mut id).ok()?;
            let copy: IDCompositionVisual2 = IUnknown::from_raw(raw).cast()?;
            let holder = stage.device.CreateVisual()?;
            holder.AddVisual(&copy, true, None)?;
            let corner = |x: usize, y: usize| (x as f32 / columns as f32, y as f32 / rows as f32);
            let (from, to) = (corner(i % columns, i / columns), corner(i % columns + 1, i / columns + 1));
            holder.SetClip2(&Self::clip(size, from, to))?;
            group.AddVisual(&holder, true, None)?;
            double.cells.push(Cell { visual: holder.cast()?, id, from, to });
        }
        stage.root.AddVisual(&group, true, None)?;
        Ok(double)
    }

    fn properties(size: (f32, f32)) -> DWM_THUMBNAIL_PROPERTIES {
        let whole = RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
        // Последний флаг не описан: копию можно наклонять и растягивать.
        DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_OPACITY | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY | 0x0400_0000,
            rcDestination: whole,
            rcSource: whole,
            opacity: 255,
            fVisible: TRUE,
            fSourceClientAreaOnly: FALSE,
        }
    }

    /// Клетка заходит под следующую на точку, чтобы между ними не было щели.
    fn clip(size: (f32, f32), from: Point, to: Point) -> D2D_RECT_F {
        D2D_RECT_F {
            left: (from.0 * size.0).floor(),
            top: (from.1 * size.1).floor(),
            right: (to.0 * size.0 + 1.0).min(size.0),
            bottom: (to.1 * size.1 + 1.0).min(size.1),
        }
    }

    /// Окно сменило размер. Это намного быстрее, чем сделать новую копию.
    pub unsafe fn resize(&mut self, size: (f32, f32)) -> Result<()> {
        for c in &self.cells {
            DwmUpdateThumbnailProperties(c.id, &Self::properties(size))?;
            c.visual.SetClip2(&Self::clip(size, c.from, c.to))?;
        }
        self.size = size;
        Ok(())
    }

    /// `at` говорит, где на экране стоит точка окна, заданная в его долях.
    pub unsafe fn pose(&self, opacity: f32, at: impl Fn(f32, f32) -> Point) -> Result<()> {
        let (w, h) = self.size;
        for c in &self.cells {
            let (l, t, r, b) = (c.from.0, c.from.1, c.to.0, c.to.1);
            let m = quad(Area::new(l * w, t * h, (r - l) * w, (b - t) * h), [at(l, t), at(r, t), at(r, b), at(l, b)]);
            c.visual.SetTransform2((&m as *const Matrix4x4).cast())?;
        }
        self.group.SetOpacity2(opacity)
    }

    pub unsafe fn remove(self, stage: &Stage) {
        let _ = stage.root.RemoveVisual(&self.group);
        for c in &self.cells {
            let _ = DwmUnregisterThumbnail(c.id);
        }
    }
}

/// Переводит прямоугольник `from` в четырёхугольник: углы по часовой стрелке от левого верхнего.
pub fn quad(from: Area, p: [Point; 4]) -> Matrix4x4 {
    let d = |a: Point, b: Point| (a.0 - b.0, a.1 - b.1);
    let (one, two) = (d(p[1], p[2]), d(p[3], p[2]));
    let s = (p[0].0 - p[1].0 + p[2].0 - p[3].0, p[0].1 - p[1].1 + p[2].1 - p[3].1);
    let area = one.0 * two.1 - two.0 * one.1;
    // Перспектива; у параллелограмма её нет.
    let (g, h) = if area.abs() < 1e-3 { (0.0, 0.0) } else { ((s.0 * two.1 - two.0 * s.1) / area, (one.0 * s.1 - s.0 * one.1) / area) };
    let row = |p0: f32, p1: f32, p3: f32| (p1 - p0 + g * p1, p3 - p0 + h * p3, p0);
    let (x, y) = (row(p[0].0, p[1].0, p[3].0), row(p[0].1, p[1].1, p[3].1));
    let (ux, vy) = (1.0 / from.w.max(0.01), 1.0 / from.h.max(0.01));
    let (u, v) = (-from.x * ux, -from.y * vy);
    Matrix4x4 {
        M11: x.0 * ux,
        M12: y.0 * ux,
        M14: g * ux,
        M21: x.1 * vy,
        M22: y.1 * vy,
        M24: h * vy,
        M33: 1.0,
        M41: x.0 * u + x.1 * v + x.2,
        M42: y.0 * u + y.1 * v + y.2,
        M44: g * u + h * v + 1.0,
        ..Default::default()
    }
}

pub fn class_of(hwnd: HWND) -> String {
    let mut class = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..n])
}

pub fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut value as *mut u32).cast(), 4) }.is_ok() && value != 0
}

pub fn place(hwnd: HWND) -> Option<Area> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    let a = Area::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    // Свёрнутое окно Windows ставит далеко за край экрана.
    (!unsafe { IsIconic(hwnd) }.as_bool() && a.w >= SMALLEST.0 && a.h >= SMALLEST.1).then_some(a)
}

/// Окно не наше дело: стоит за краем всех экранов (там свои окна держат проверки) или занято обзором.
/// Полёты возвращают на экран всё, что осталось спрятанным, и без второго условия вернули бы и окна обзора.
pub fn outside(hwnd: HWND) -> bool {
    beyond(hwnd) || matches!(holder(hwnd), Holder::Overview | Holder::Returned)
}

fn beyond(hwnd: HWND) -> bool {
    !cfg!(test) && unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) }.is_invalid()
}

/// Обычное окно программы, а не меню, подсказка или полноэкранная игра.
pub unsafe fn flies(hwnd: HWND) -> bool {
    let (style, ex) = (GetWindowLongW(hwnd, GWL_STYLE) as u32, GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
    let titled = style & WS_CAPTION.0 == WS_CAPTION.0;
    if style & WS_VISIBLE.0 == 0 || style & WS_CHILD.0 != 0 || ex & WS_EX_TOOLWINDOW.0 != 0 || !titled && ex & WS_EX_APPWINDOW.0 == 0 {
        return false;
    }
    if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) || beyond(hwnd) || holder(hwnd) == Holder::Returned {
        return false;
    }
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !titled && GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
        let (mut r, m) = (RECT::default(), info.rcMonitor);
        if GetWindowRect(hwnd, &mut r).is_ok() && r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom {
            return false;
        }
    }
    true
}
