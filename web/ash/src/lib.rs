//! The web build has no Vulkan. The code it shares with the Vulkan renderer
//! (src/frame.rs) uses three of its plain structures; here they are alone.
pub mod vk {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Extent2D {
        pub width: u32,
        pub height: u32,
    }
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Offset2D {
        pub x: i32,
        pub y: i32,
    }
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Rect2D {
        pub offset: Offset2D,
        pub extent: Extent2D,
    }
}
