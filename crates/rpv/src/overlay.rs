//! Subtitle layout with cmap-based fallback and readable variable-font weight.
use rpv_core::Attachment;
pub struct TextRenderer { catalog: rpv_text::catalog::Catalog }
impl TextRenderer {
    pub fn new(attachments: &[Attachment], override_font: Option<&std::path::Path>) -> Self {
        let attachments: Vec<_> = attachments.iter().map(|a| (a.name.clone(),a.data.clone())).collect();
        Self { catalog: rpv_text::catalog::Catalog::discover(&attachments,override_font) }
    }
    pub fn pack(&mut self, text: &str, width: u32, height: u32, video_height: u32, progress: Option<f64>) -> Result<Vec<u32>, String> {
        let size = (video_height as f32/24.0).max(12.0);
        let baseline = ((height+video_height)/2) as i32-(video_height/12).max(16) as i32;
        let (mut words,text_width) = self.catalog.pack(text,size,width,baseline)?;
        if text_width > width.saturating_sub(24) {
            let size = (size*width.saturating_sub(24) as f32/text_width as f32).max(1.0);
            words = self.catalog.pack(text,size,width,baseline)?.0;
        }
        if let Some(progress) = progress {
            let x = width/16; let w = width-width/8; let y = height-(height/24).max(8); let h = (height/180).max(2);
            let count = words[1]; let at = 2+8*count as usize;
            words.splice(at..at,[x,y,w,h,0,0,0xcc555555,1, x,y,(w as f64*progress.clamp(0.0,1.0)) as u32,h,0,0,0xffeeeeee,1]);
            words[1] += 2;
        }
        Ok(words)
    }
}
