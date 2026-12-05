//! Interface table indices and the method names of each interface (space-separated, from slot
//! 0, `IUnknown` first), for the log line of an unimplemented method.

use super::com::Iface;

pub const DXGI_FACTORY: usize = 0;
pub const DXGI_ADAPTER: usize = 1;
pub const DXGI_OUTPUT: usize = 2;
pub const DXGI_DEVICE: usize = 3;
pub const DXGI_SWAPCHAIN: usize = 4;
pub const D3D11_DEVICE: usize = 5;
pub const D3D11_CONTEXT: usize = 6;
pub const D3D11_TEXTURE2D: usize = 7;
pub const D3D11_RTV: usize = 8;
/// First placeholder interface: `DUMMY_BASE + k` is `DUMMY_KINDS[k]`.
pub const DUMMY_BASE: usize = 9;
pub const D3D11_BUFFER: usize = 9;
pub const D3D11_TEXTURE1D: usize = 10;
pub const D3D11_TEXTURE3D: usize = 11;
pub const D3D11_SHADERRESOURCEVIEW: usize = 12;
pub const D3D11_UNORDEREDACCESSVIEW: usize = 13;
pub const D3D11_DEPTHSTENCILVIEW: usize = 14;
pub const D3D11_INPUTLAYOUT: usize = 15;
pub const D3D11_VERTEXSHADER: usize = 16;
pub const D3D11_GEOMETRYSHADER: usize = 17;
pub const D3D11_PIXELSHADER: usize = 18;
pub const D3D11_HULLSHADER: usize = 19;
pub const D3D11_DOMAINSHADER: usize = 20;
pub const D3D11_COMPUTESHADER: usize = 21;
pub const D3D11_CLASSLINKAGE: usize = 22;
pub const D3D11_BLENDSTATE: usize = 23;
pub const D3D11_DEPTHSTENCILSTATE: usize = 24;
pub const D3D11_RASTERIZERSTATE: usize = 25;
pub const D3D11_SAMPLERSTATE: usize = 26;
pub const D3D11_QUERY: usize = 27;
pub const D3D11_PREDICATE: usize = 28;
pub const D3D11_COUNTER: usize = 29;
pub const D3D11_FENCE: usize = 30;
pub const D3D11_COMMANDLIST: usize = 31;
pub const D3D11_DEVICECONTEXTSTATE: usize = 32;
pub const D3D11_MULTITHREAD: usize = 33;

pub static IFACES: &[Iface] = &[
    Iface {
        name: "IDXGIFactory",
        slots: "QueryInterface AddRef Release SetPrivateData SetPrivateDataInterface GetPrivateData GetParent EnumAdapters MakeWindowAssociation GetWindowAssociation CreateSwapChain CreateSoftwareAdapter EnumAdapters1 IsCurrent IsWindowedStereoEnabled CreateSwapChainForHwnd CreateSwapChainForCoreWindow GetSharedResourceAdapterLuid RegisterStereoStatusWindow RegisterStereoStatusEvent UnregisterStereoStatus RegisterOcclusionStatusWindow RegisterOcclusionStatusEvent UnregisterOcclusionStatus CreateSwapChainForComposition GetCreationFlags EnumAdapterByLuid EnumWarpAdapter CheckFeatureSupport EnumAdapterByGpuPreference RegisterAdaptersChangedEvent UnregisterAdaptersChangedCookie",
    },
    Iface {
        name: "IDXGIAdapter",
        slots: "QueryInterface AddRef Release SetPrivateData SetPrivateDataInterface GetPrivateData GetParent EnumOutputs GetDesc CheckInterfaceSupport GetDesc1 GetDesc2 RegisterHardwareContentProtectionTeardownStatusEvent UnregisterHardwareContentProtectionTeardownStatus QueryVideoMemoryInfo SetVideoMemoryReservation RegisterVideoMemoryBudgetChangeNotificationEvent UnregisterVideoMemoryBudgetChangeNotification GetDesc3",
    },
    Iface {
        name: "IDXGIOutput",
        slots: "QueryInterface AddRef Release SetPrivateData SetPrivateDataInterface GetPrivateData GetParent GetDesc GetDisplayModeList FindClosestMatchingMode WaitForVBlank TakeOwnership ReleaseOwnership GetGammaControlCapabilities SetGammaControl GetGammaControl SetDisplaySurface GetDisplaySurfaceData GetFrameStatistics GetDisplayModeList1 FindClosestMatchingMode1 GetDisplaySurfaceData1 DuplicateOutput SupportsOverlays CheckOverlaySupport CheckOverlayColorSpaceSupport DuplicateOutput1 GetDesc1 CheckHardwareCompositionSupport",
    },
    Iface {
        name: "IDXGIDevice",
        slots: "QueryInterface AddRef Release SetPrivateData SetPrivateDataInterface GetPrivateData GetParent GetAdapter CreateSurface QueryResourceResidency SetGPUThreadPriority GetGPUThreadPriority SetMaximumFrameLatency GetMaximumFrameLatency OfferResources ReclaimResources EnqueueSetEvent Trim OfferResources1 ReclaimResources1",
    },
    Iface {
        name: "IDXGISwapChain",
        slots: "QueryInterface AddRef Release SetPrivateData SetPrivateDataInterface GetPrivateData GetParent GetDevice Present GetBuffer SetFullscreenState GetFullscreenState GetDesc ResizeBuffers ResizeTarget GetContainingOutput GetFrameStatistics GetLastPresentCount GetDesc1 GetFullscreenDesc GetHwnd GetCoreWindow Present1 IsTemporaryMonoSupported GetRestrictToOutput SetBackgroundColor GetBackgroundColor SetRotation GetRotation SetSourceSize GetSourceSize SetMaximumFrameLatency GetMaximumFrameLatency GetFrameLatencyWaitableObject SetMatrixTransform GetMatrixTransform GetCurrentBackBufferIndex CheckColorSpaceSupport SetColorSpace1 ResizeBuffers1 SetHDRMetaData",
    },
    Iface {
        name: "ID3D11Device",
        slots: "QueryInterface AddRef Release CreateBuffer CreateTexture1D CreateTexture2D CreateTexture3D CreateShaderResourceView CreateUnorderedAccessView CreateRenderTargetView CreateDepthStencilView CreateInputLayout CreateVertexShader CreateGeometryShader CreateGeometryShaderWithStreamOutput CreatePixelShader CreateHullShader CreateDomainShader CreateComputeShader CreateClassLinkage CreateBlendState CreateDepthStencilState CreateRasterizerState CreateSamplerState CreateQuery CreatePredicate CreateCounter CreateDeferredContext OpenSharedResource CheckFormatSupport CheckMultisampleQualityLevels CheckCounterInfo CheckCounter CheckFeatureSupport GetPrivateData SetPrivateData SetPrivateDataInterface GetFeatureLevel GetCreationFlags GetDeviceRemovedReason GetImmediateContext SetExceptionMode GetExceptionMode GetImmediateContext1 CreateDeferredContext1 CreateBlendState1 CreateRasterizerState1 CreateDeviceContextState OpenSharedResource1 OpenSharedResourceByName GetImmediateContext2 CreateDeferredContext2 GetResourceTiling CheckMultisampleQualityLevels1 CreateTexture2D1 CreateTexture3D1 CreateRasterizerState2 CreateShaderResourceView1 CreateUnorderedAccessView1 CreateRenderTargetView1 CreateQuery1 GetImmediateContext3 CreateDeferredContext3 WriteToSubresource ReadFromSubresource RegisterDeviceRemovedEvent UnregisterDeviceRemoved OpenSharedFence CreateFence",
    },
    Iface {
        name: "ID3D11DeviceContext",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface VSSetConstantBuffers PSSetShaderResources PSSetShader PSSetSamplers VSSetShader DrawIndexed Draw Map Unmap PSSetConstantBuffers IASetInputLayout IASetVertexBuffers IASetIndexBuffer DrawIndexedInstanced DrawInstanced GSSetConstantBuffers GSSetShader IASetPrimitiveTopology VSSetShaderResources VSSetSamplers Begin End GetData SetPredication GSSetShaderResources GSSetSamplers OMSetRenderTargets OMSetRenderTargetsAndUnorderedAccessViews OMSetBlendState OMSetDepthStencilState SOSetTargets DrawAuto DrawIndexedInstancedIndirect DrawInstancedIndirect Dispatch DispatchIndirect RSSetState RSSetViewports RSSetScissorRects CopySubresourceRegion CopyResource UpdateSubresource CopyStructureCount ClearRenderTargetView ClearUnorderedAccessViewUint ClearUnorderedAccessViewFloat ClearDepthStencilView GenerateMips SetResourceMinLOD GetResourceMinLOD ResolveSubresource ExecuteCommandList HSSetShaderResources HSSetShader HSSetSamplers HSSetConstantBuffers DSSetShaderResources DSSetShader DSSetSamplers DSSetConstantBuffers CSSetShaderResources CSSetUnorderedAccessViews CSSetShader CSSetSamplers CSSetConstantBuffers VSGetConstantBuffers PSGetShaderResources PSGetShader PSGetSamplers VSGetShader PSGetConstantBuffers IAGetInputLayout IAGetVertexBuffers IAGetIndexBuffer GSGetConstantBuffers GSGetShader IAGetPrimitiveTopology VSGetShaderResources VSGetSamplers GetPredication GSGetShaderResources GSGetSamplers OMGetRenderTargets OMGetRenderTargetsAndUnorderedAccessViews OMGetBlendState OMGetDepthStencilState SOGetTargets RSGetState RSGetViewports RSGetScissorRects HSGetShaderResources HSGetShader HSGetSamplers HSGetConstantBuffers DSGetShaderResources DSGetShader DSGetSamplers DSGetConstantBuffers CSGetShaderResources CSGetUnorderedAccessViews CSGetShader CSGetSamplers CSGetConstantBuffers ClearState Flush GetType GetContextFlags FinishCommandList CopySubresourceRegion1 UpdateSubresource1 DiscardResource DiscardView VSSetConstantBuffers1 HSSetConstantBuffers1 DSSetConstantBuffers1 GSSetConstantBuffers1 PSSetConstantBuffers1 CSSetConstantBuffers1 VSGetConstantBuffers1 HSGetConstantBuffers1 DSGetConstantBuffers1 GSGetConstantBuffers1 PSGetConstantBuffers1 CSGetConstantBuffers1 SwapDeviceContextState ClearView DiscardView1 UpdateTileMappings CopyTileMappings CopyTiles UpdateTiles ResizeTilePool TiledResourceBarrier IsAnnotationEnabled SetMarkerInt BeginEventInt EndEvent Flush1 SetHardwareProtectionState GetHardwareProtectionState Signal Wait",
    },
    Iface {
        name: "ID3D11Texture2D",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface GetType SetEvictionPriority GetEvictionPriority GetDesc GetDesc1",
    },
    Iface {
        name: "ID3D11RenderTargetView",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface GetResource GetDesc GetDesc1",
    },
    Iface {
        name: "ID3D11Buffer",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface GetType SetEvictionPriority GetEvictionPriority GetDesc",
    },
    Iface {
        name: "ID3D11Texture1D",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11Texture3D",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11ShaderResourceView",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface GetResource GetDesc GetDesc1",
    },
    Iface {
        name: "ID3D11UnorderedAccessView",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface GetResource GetDesc GetDesc1",
    },
    Iface {
        name: "ID3D11DepthStencilView",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface GetResource GetDesc GetDesc1",
    },
    Iface {
        name: "ID3D11InputLayout",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11VertexShader",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11GeometryShader",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11PixelShader",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11HullShader",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11DomainShader",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11ComputeShader",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11ClassLinkage",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11BlendState",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11DepthStencilState",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11RasterizerState",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11SamplerState",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11Query",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface GetDataSize GetDesc GetDesc1",
    },
    Iface {
        name: "ID3D11Predicate",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11Counter",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11Fence",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface CreateSharedHandle GetCompletedValue SetEventOnCompletion",
    },
    Iface {
        name: "ID3D11CommandList",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11DeviceContextState",
        slots: "QueryInterface AddRef Release GetDevice GetPrivateData SetPrivateData SetPrivateDataInterface",
    },
    Iface {
        name: "ID3D11Multithread",
        slots: "QueryInterface AddRef Release Enter Leave SetMultithreadProtected GetMultithreadProtected",
    },
];

/// Placeholder kinds, in table order.
pub const DUMMY_KINDS: usize = 24;
