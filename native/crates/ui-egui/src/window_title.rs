pub(super) const ANALYSIS: &str = "振动诊断软件";
pub(super) const TEST: &str = "VNA";

pub(super) fn acquisition(
    backend: &str,
    model: Option<&str>,
    device: Option<&str>,
    filename: Option<&str>,
) -> String {
    let model = model.filter(|model| !model.is_empty());
    let product = match backend {
        "ni" => model.unwrap_or("NI-DAQmx"),
        "usb" => model.unwrap_or("USB2404（待配置）"),
        "netdaq" => model.unwrap_or("NetDAQ（待配置）"),
        "simulated" => "模拟设备",
        "replay" => "离线回放",
        _ => model.unwrap_or_default(),
    };
    let mut title = TEST.to_owned();
    if !product.is_empty() {
        title.push_str(" - ");
        title.push_str(product);
    }
    if let Some(name) = device.filter(|name| !name.is_empty()) {
        title.push_str(" (");
        title.push_str(name);
        title.push(')');
    }
    if let Some(name) = filename.filter(|name| !name.is_empty()) {
        title.push_str(" - ");
        title.push_str(name);
    }
    title
}
