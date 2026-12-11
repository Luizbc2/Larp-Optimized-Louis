use super::*;

const SCENE: (u32, u32) = (1920, 1080);
const INTERFACE: (u32, u32) = (3840, 2160);

#[test]
fn output_override_preserves_existing_size_selection_when_unset() {
    assert_eq!(
        present_size(SCENE, [INTERFACE].into_iter(), None),
        INTERFACE
    );
    assert_eq!(
        present_size(SCENE, [INTERFACE].into_iter(), Some(SCENE)),
        SCENE
    );
}

#[test]
#[ignore = "requires a D3D12 GPU"]
fn composites_a_4k_interface_into_the_1080p_frame() {
    let host = host().unwrap();
    let list = host.new_list().unwrap();
    let output = present_size(SCENE, [INTERFACE].into_iter(), Some(SCENE));
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let texture = |(width, height)| {
        crate::dlssfg::texture(
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(width),
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        )
        .unwrap()
    };
    let scene = texture(SCENE);
    let interface = texture(INTERFACE);
    let back = texture(output);
    let size = [output.0, output.1];
    for (index, (texture, color)) in [
        (&scene, [0.5, 0.0, 0.0, 1.0]),
        (&interface, [0.0, 0.0, 0.5, 0.5]),
    ]
    .into_iter()
    .enumerate()
    {
        let target = host.rtv(index as u32, Some(texture), None);
        // SAFETY: these resources are live, in render-target state, on an open list.
        unsafe {
            list.list.ClearRenderTargetView(target, &color, None);
            list.list.ResourceBarrier(&[transition(
                texture,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            )]);
        }
    }
    let target = host.rtv(2, Some(&back), None);
    assert!(crate::planes::record_to(
        host, &list.list, target, size, format, &scene, format, false, None
    ));
    assert!(crate::planes::record_to(
        host, &list.list, target, size, format, &interface, format, true, None
    ));
    // SAFETY: the list and rendered texture are live.
    unsafe {
        list.list.ResourceBarrier(&[transition(
            &back,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
    }
    let (buffer, footprint) = crate::capture::read_back(&host.device, &list.list, &back).unwrap();
    list.close();
    host.execute(&[&list]);

    assert_eq!(
        (footprint.Footprint.Width, footprint.Footprint.Height),
        SCENE
    );
    let pitch = footprint.Footprint.RowPitch as usize;
    let offset = footprint.Offset as usize;
    let pixel_offsets = [
        offset + 4,
        offset + 540 * pitch + 960 * 4,
        offset + 1079 * pitch + 1919 * 4,
    ];
    let range = D3D12_RANGE {
        Begin: offset,
        End: offset + pitch * 1080,
    };
    let mut mapped = std::ptr::null_mut();
    // SAFETY: execute waited for the readback, and the addresses are within the mapped rows.
    let pixels = unsafe {
        buffer.Map(0, Some(&range), Some(&mut mapped)).unwrap();
        let pixels = pixel_offsets.map(|at| mapped.cast::<u8>().add(at).cast::<[u8; 4]>().read());
        buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        pixels
    };
    for rgba in pixels {
        let expected = [64u8, 0, 128, 255];
        assert!(
            rgba.iter()
                .zip(expected)
                .all(|(&actual, expected)| actual.abs_diff(expected) <= 1),
            "{rgba:?}"
        );
    }
    assert_eq!(
        crate::fsrfg::frame_geometry(size, Some(size), None),
        (size, [0, 0, 1920, 1080])
    );
}
