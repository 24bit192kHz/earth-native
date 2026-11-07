//! Opt-in driver statistics for the Earth and cloud pre-pass pipelines.
//!
//! SPIR-V instruction counts do not measure physical register allocation.
//! `EARTH_NATIVE_SHADER_STATS=1` asks the driver for its compiled executable
//! statistics; ordinary runs neither enable the extension nor capture stats.

use ash::{vk, Instance};

pub(super) fn supported(instance: &Instance, physical_device: vk::PhysicalDevice) -> bool {
    if std::env::var_os("EARTH_NATIVE_SHADER_STATS").is_none_or(|value| value != "1") {
        return false;
    }
    let available = unsafe { instance.enumerate_device_extension_properties(physical_device) };
    let extension = match available {
        Ok(extensions) => extensions.iter().any(|extension| {
            extension.extension_name_as_c_str().is_ok_and(|name| {
                name == ash::khr::pipeline_executable_properties::NAME
            })
        }),
        Err(error) => {
            eprintln!("earth-native: shader-stats unavailable: extension query failed: {error}");
            return false;
        }
    };
    if !extension {
        eprintln!("earth-native: shader-stats unavailable: VK_KHR_pipeline_executable_properties unsupported");
        return false;
    }
    let mut executable = vk::PhysicalDevicePipelineExecutablePropertiesFeaturesKHR::default();
    let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut executable);
    unsafe { instance.get_physical_device_features2(physical_device, &mut features) };
    if executable.pipeline_executable_info != vk::TRUE {
        eprintln!("earth-native: shader-stats unavailable: pipelineExecutableInfo unsupported");
        return false;
    }
    true
}

pub(super) fn log(loader: &ash::khr::pipeline_executable_properties::Device, pipeline: vk::Pipeline, label: &str) {
    let info = vk::PipelineInfoKHR::default().pipeline(pipeline);
    let executables = match unsafe { loader.get_pipeline_executable_properties(&info) } {
        Ok(executables) => executables,
        Err(error) => {
            eprintln!("earth-native: shader-stats unavailable: executable query failed: {error}");
            return;
        }
    };
    if executables.is_empty() {
        eprintln!("earth-native: shader-stats unavailable: driver returned no executables");
    }
    for (index, executable) in executables.iter().enumerate() {
        let name = executable.name_as_c_str().map(|name| name.to_string_lossy()).unwrap_or_default();
        eprintln!("earth-native: shader-stats pipeline={label} executable={index} name={name:?} stages=0x{:x} subgroup_size={}",
            executable.stages.as_raw(), executable.subgroup_size);
        let info = vk::PipelineExecutableInfoKHR::default().pipeline(pipeline).executable_index(index as u32);
        let statistics = match unsafe { loader.get_pipeline_executable_statistics(&info) } {
            Ok(statistics) => statistics,
            Err(error) => {
                eprintln!("earth-native: shader-stats executable={index} unavailable: statistics query failed: {error}");
                continue;
            }
        };
        if statistics.is_empty() {
            eprintln!("earth-native: shader-stats executable={index} unavailable: driver returned no statistics");
        }
        for statistic in statistics {
            let name = statistic.name_as_c_str().map(|name| name.to_string_lossy()).unwrap_or_default();
            let description = statistic.description_as_c_str().map(|text| text.to_string_lossy()).unwrap_or_default();
            // The Vulkan format tags select the valid member of this union.
            let value = unsafe {
                match statistic.format {
                    vk::PipelineExecutableStatisticFormatKHR::BOOL32 => (statistic.value.b32 != vk::FALSE).to_string(),
                    vk::PipelineExecutableStatisticFormatKHR::INT64 => statistic.value.i64.to_string(),
                    vk::PipelineExecutableStatisticFormatKHR::UINT64 => statistic.value.u64.to_string(),
                    vk::PipelineExecutableStatisticFormatKHR::FLOAT64 => statistic.value.f64.to_string(),
                    _ => "unknown-format".to_owned(),
                }
            };
            eprintln!("earth-native: shader-stats pipeline={label} executable={index} statistic={name:?} value={value} description={description:?}");
        }
    }
}
