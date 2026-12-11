# 4. Vulkan only

Status: accepted (#11)

Zero-copy video imports VA-API DMA-BUFs into Vulkan through `wgpu::hal`. OpenGL cannot
do that, and supporting two backends would double the GPU code.

Decision: wgpu with the Vulkan backend only, on the adapter that decodes video.

Consequences: no support for machines without Vulkan.
