use disktop_core::Result;
use serde_json::json;

use super::{emit, exit_for, print_lines, print_warnings};
use crate::context::CliContext;
use crate::output::{
    encode_capability, encode_device, encode_filesystem, encode_storage_volume,
    encode_unmounted_volume,
};
use crate::text::{device_lines, filesystem_lines, volume_lines};

pub fn run_devices(context: &CliContext, as_json: bool) -> Result<i32> {
    let view = context.dashboard.inventory()?;
    let exit_code = exit_for(view.complete);

    if as_json {
        let data = json!({
            "capability": encode_capability(&view.capability),
            "devices": view.devices.iter().map(encode_device).collect::<Vec<_>>(),
            "filesystems": view.filesystems.iter().map(encode_filesystem).collect::<Vec<_>>(),
            "unmounted": view.unmounted.iter().map(encode_unmounted_volume).collect::<Vec<_>>(),
            "volumes": view.volumes.iter().map(encode_storage_volume).collect::<Vec<_>>(),
        });
        emit(
            context,
            "devices",
            view.complete,
            exit_code,
            &view.warnings,
            data,
        );
        return Ok(exit_code);
    }

    let units = context.settings.units;
    print_lines(context, device_lines(&view.devices, units));
    context.output.stdout("\n");
    print_lines(context, filesystem_lines(&view.filesystems, units));
    if !view.volumes.is_empty() {
        context.output.stdout("\n");
        print_lines(context, volume_lines(&view.volumes, units));
    }
    print_warnings(context, &view.warnings);
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use crate::commands::testing::Fake;

    #[test]
    fn units_change_presentation_and_no_byte_value() {
        let fake = Fake::new();
        assert!(fake.run(&["devices", "--units", "iec"]).out.contains("GiB"));
        let si = fake.run(&["devices", "--units", "si"]).out;
        assert!(si.contains("GB") && !si.contains("GiB"));
        let json = fake.run(&["devices", "--units", "si", "--json"]).envelope();
        assert_eq!(json["command"], "devices");
        assert_eq!(
            json["data"]["filesystems"][0]["totalBytes"],
            "1000000000000"
        );
    }
}
