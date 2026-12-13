use super::*;
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*, Dxgi::*};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

#[test]
#[ignore = "isolated AMD DX12 with XeSS 3.0.2, LARP_XESS_PATH, LARP_XESS_FG=2 and LARP_XESS_3X=1 or 0"]
fn synthetic_live_multiplier() {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    let host = crate::host::host().expect("hardware");
    let device = &host.device;
    println!("XeSS adapter {}", host.adapter_name());
    let three = std::env::var_os("LARP_XESS_3X").is_some_and(|v| v == "1");
    // SAFETY: standalone test in a fresh process, hidden window, no game.
    // All resources survive their last queue fence and Present.
    unsafe {
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
            .unwrap();
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("XeSS test"),
            WS_POPUP,
            0,
            0,
            1920,
            1080,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 1920,
            Height: 1080,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let chain = swap_chain(&factory, device, &queue, hwnd, &desc).expect("XeSS swap chain");
        println!(
            "initial {:?}, three available {}",
            control(),
            three_available()
        );
        assert_eq!(three_available(), three);
        assert_eq!(control(), Some((2, true)));
        assert!(!request(4));
        if !three {
            assert!(!request(3));
        }
        let texture = |width, height, format, state| {
            crate::dlssfg::texture(
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: width,
                    Height: height,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: desc.SampleDesc,
                    ..Default::default()
                },
                state,
            )
            .unwrap()
        };
        let scene = texture(1920, 1080, desc.Format, D3D12_RESOURCE_STATE_COPY_SOURCE);
        let depth = texture(
            1280,
            720,
            DXGI_FORMAT_R32_FLOAT,
            crate::dlssfg::XEFG_INPUT_STATE,
        );
        let vectors = texture(
            1280,
            720,
            DXGI_FORMAT_R16G16_FLOAT,
            crate::dlssfg::XEFG_INPUT_STATE,
        );
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        let mut tick = 0;
        let modes: &[u32] = if three {
            &[2, 3, 2, 0, 3, 2]
        } else {
            &[2, 0, 2]
        };
        for &mode in modes {
            assert!(request(mode));
            let mut reports = Vec::new();
            for i in 0..16 {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                let alloc: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .unwrap();
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                    .unwrap();
                let back: ID3D12Resource =
                    chain.GetBuffer(chain.GetCurrentBackBufferIndex()).unwrap();
                let _keep = tag_with(
                    &list,
                    &scene,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    [1920, 1080],
                    || {
                        Some(crate::dlssfg::XefgInputs {
                            depth: depth.clone(),
                            vectors: vectors.clone(),
                            vectors_size: [1280, 720],
                            vectors_scale: [1., 1.],
                            jitter: [0., 0.],
                            reset: tick == 0,
                            depth_inverted: true,
                            vectors_jittered: false,
                            vectors_at_output: false,
                            camera: None,
                        })
                    },
                );
                list.ResourceBarrier(&[crate::host::transition(
                    &back,
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                list.CopyResource(&back, &scene);
                list.ResourceBarrier(&[crate::host::transition(
                    &back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PRESENT,
                )]);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                before_present();
                chain.Present(0, DXGI_PRESENT(0)).ok().unwrap();
                after_present();
                tick += 1;
                queue.Signal(&fence, tick).unwrap();
                fence.SetEventOnCompletion(tick, event).unwrap();
                assert_eq!(WaitForSingleObject(event, 5000), WAIT_OBJECT_0);
                device.GetDeviceRemovedReason().unwrap();
                if i >= 5 {
                    let guard = held();
                    let r = guard.as_ref().unwrap();
                    let mut status = PresentStatus::default();
                    assert_eq!((api().unwrap().last_status)(r.fg, &mut status), SUCCESS);
                    assert!(status.frame_gen_result >= 0);
                    reports.push(status.frames_presented);
                }
                std::thread::sleep(std::time::Duration::from_millis(28));
            }
            println!("selected {mode}, settled SDK frames per present {reports:?}");
            assert!(reports.iter().all(|&n| n == mode.max(1)));
        }
        CloseHandle(event).unwrap();
        drop(chain);
        let running = held().take().unwrap();
        let api = api().unwrap();
        set_test_destroy(api.provider, running.fg);
        DestroyWindow(hwnd).unwrap();
    }
}

unsafe fn set_test_destroy(provider: usize, fg: Handle) {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: official xefgSwapChainDestroy export and a live, idle context.
    unsafe {
        let ptr = GetProcAddress(provider as _, c"xefgSwapChainDestroy".as_ptr().cast()).unwrap();
        let destroy: unsafe extern "C" fn(Handle) -> i32 = std::mem::transmute(ptr);
        assert_eq!(destroy(fg), SUCCESS);
    }
}
