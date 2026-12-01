//! The entrance is drawn in terminal half-cells, with a finite firing sequence.
//! No bitmap protocol, background thread, random frame state, or idle animation.
use ratatui::{buffer::Buffer, layout::Rect, style::Color};
use crate::theme::{mix, rgb, Pal};

pub const DURATION_MS: u64 = 1800;

struct Canvas { w: usize, h: usize, scale: f32, pixels: Vec<Color> }
impl Canvas {
    fn new(w: usize, h: usize, scale: f32, ground: Color) -> Self {
        Self { w, h, scale, pixels: vec![ground; w*h] }
    }
    fn pixel(&mut self, x: i32, y: i32, color: Color) {
        if x>=0 && y>=0 && (x as usize)<self.w && (y as usize)<self.h {
            self.pixels[y as usize*self.w+x as usize] = color;
        }
    }
    fn line(&mut self, a: (f32,f32), b: (f32,f32), color: Color) {
        let (x0,y0,x1,y1) = (a.0*self.scale,a.1*self.scale,b.0*self.scale,b.1*self.scale);
        let steps = (x1-x0).abs().max((y1-y0).abs()).ceil() as usize;
        for k in 0..=steps {
            let t = k as f32/steps.max(1) as f32;
            self.pixel((x0+(x1-x0)*t).round() as i32,(y0+(y1-y0)*t).round() as i32,color);
        }
    }
    fn polygon(&mut self, points: &[(f32,f32)], color: Color) {
        let mut edges = Vec::with_capacity(points.len());
        for y in 0..self.h {
            let yy = (y as f32+0.5)/self.scale;
            edges.clear();
            for i in 0..points.len() {
                let (a,b) = (points[i],points[(i+1)%points.len()]);
                if (a.1<=yy && b.1>yy) || (b.1<=yy && a.1>yy) {
                    edges.push((a.0+(yy-a.1)/(b.1-a.1)*(b.0-a.0))*self.scale);
                }
            }
            edges.sort_by(|a,b| a.total_cmp(b));
            for edge in edges.chunks_exact(2) {
                for x in (edge[0]-0.5).ceil() as i32..(edge[1]-0.5).ceil() as i32 { self.pixel(x,y as i32,color); }
            }
        }
    }
}

fn arch(cx: f32, cy: f32, radius: f32, floor: f32) -> Vec<(f32,f32)> {
    let mut p = vec![(cx-radius,floor)];
    for k in 0..=24 {
        let a = std::f32::consts::PI*(1.0+k as f32/24.0);
        p.push((cx+radius*a.cos(),cy+radius*a.sin()));
    }
    p.push((cx+radius,floor)); p
}
fn ease(t: f32) -> f32 { let t=t.clamp(0.0,1.0); t*t*(3.0-2.0*t) }

pub fn draw(buf: &mut Buffer, r: Rect, seconds: f32, pal: &Pal) {
    if r.width<8 || r.height<4 { return; }
    let scale = (r.width as f32/104.0).min(r.height as f32*2.0/64.0);
    let (w,h) = ((104.0*scale).floor() as usize,(64.0*scale).floor() as usize);
    let mut c = Canvas::new(w,h,scale,pal.ground);
    let t = seconds.clamp(0.0,DURATION_MS as f32/1000.0);
    let heat = ease((t-0.65)/1.0);
    let mortar=rgb(0x382B27);
    let clay=rgb(0xA7684D);
    let lit_clay=rgb(0xC88B65);
    let side=rgb(0x744937);
    let amber=rgb(0xF5B46D);
    let fire=rgb(0xEC783F);
    let chamber=mix(rgb(0x221B19),rgb(0x703C25),heat);

    // The hearth projects out toward the incoming brick.
    c.polygon(&[(1.,57.),(78.,57.),(101.,45.),(40.,45.)],mix(pal.ground,clay,0.15));
    c.polygon(&[(1.,57.),(78.,57.),(78.,60.),(1.,60.)],mix(pal.ground,clay,0.22));
    c.polygon(&[(78.,57.),(101.,45.),(101.,48.),(78.,60.)],mix(pal.ground,clay,0.09));
    c.line((2.,57.),(77.,57.),mix(pal.ground,lit_clay,0.5));
    for x in [20.,39.,58.] { c.line((x,57.),(x+22.,46.),mix(pal.ground,clay,0.27)); }

    // Rear vault and chimney: a real depth silhouette, not a surrounding frame.
    c.polygon(&arch(78.,23.,20.,47.),side);
    c.polygon(&[(74.,13.),(74.,1.),(83.,1.),(83.,13.)],clay);
    c.polygon(&[(83.,1.),(89.,0.),(89.,10.),(83.,13.)],side);
    c.polygon(&[(73.,1.),(79.,0.),(89.,0.),(83.,2.)],lit_clay);
    c.line((74.,6.),(82.,6.),mortar);
    c.polygon(&[(86.,27.),(98.,22.),(98.,47.),(86.,53.)],side);
    for y in [31.,37.,43.,49.] { c.line((86.,y),(98.,y-6.),mortar); }

    // Fired masonry: rectangular courses below the arch, radial joints above it.
    c.polygon(&arch(66.,28.,20.,53.),clay);
    for y in 0..h {
        for x in 0..w {
            let (xx,yy)=((x as f32+0.5)/scale,(y as f32+0.5)/scale);
            if (46.0..86.0).contains(&xx) && (28.0..53.0).contains(&yy) {
                let row=((yy-28.)/6.) as i32;
                let brick=((xx-46.+(row%2) as f32*6.)/12.) as i32;
                let color=if (row+brick)%3==0 {lit_clay} else {clay};
                let joint=(yy-28.)%6.<0.9 || (xx-46.+(row%2) as f32*6.)%12.<0.9;
                c.pixel(x as i32,y as i32,if joint {mortar} else {color});
            }
        }
    }
    for k in 0..=8 {
        let a=std::f32::consts::PI*(1.0+k as f32/8.0);
        c.line((66.+12.*a.cos(),28.+12.*a.sin()),(66.+20.*a.cos(),28.+20.*a.sin()),mortar);
    }
    c.polygon(&arch(66.,29.,12.,51.),chamber);
    c.polygon(&[(55.,49.),(77.,49.),(77.,51.),(55.,51.)],mix(clay,amber,heat));

    // Warmth grows once as the brick enters, then holds still. Flame movement
    // uses capped time, so a settled entrance generates no continuing redraws.
    for (j,x) in [57.,62.,68.,73.].iter().enumerate() {
        let tip=39.-heat*(6.+((t*8.+j as f32*1.7).sin()+1.)*2.);
        let body=mix(chamber,fire,heat*0.9);
        c.polygon(&[(*x-2.,48.),(*x-3.,42.),(*x,tip),(*x+1.,40.),(*x+3.,37.),(*x+3.,47.)],body);
        c.polygon(&[(*x,48.),(*x-1.,43.),(*x+1.,40.),(*x+2.,48.)],mix(chamber,amber,heat));
    }

    // A single clay brick travels back into the chamber and stops on the shelf.
    let travel=ease((t-0.15)/1.1);
    let (bx,by)=(8.+49.*travel,49.-6.*travel);
    c.polygon(&[(bx-1.,by+8.),(bx+18.,by+8.),(bx+24.,by+3.),(bx+5.,by+3.)],mix(pal.ground,mortar,0.65));
    let brick=mix(rgb(0xC47B59),rgb(0xDB985C),heat);
    c.polygon(&[(bx,by),(bx+16.,by),(bx+16.,by+7.),(bx,by+7.)],brick);
    c.polygon(&[(bx,by),(bx+5.,by-4.),(bx+21.,by-4.),(bx+16.,by)],mix(rgb(0xE4AC80),amber,heat*0.4));
    c.polygon(&[(bx+16.,by),(bx+21.,by-4.),(bx+21.,by+3.),(bx+16.,by+7.)],rgb(0x8D5035));
    c.line((bx,by),(bx+15.,by),rgb(0xF0BF94));
    // Maker's mark pressed into the face, instead of a floating logo.
    c.line((bx+6.,by+2.),(bx+6.,by+5.),side);
    c.line((bx+9.,by+2.),(bx+6.,by+4.),side);
    c.line((bx+7.,by+4.),(bx+9.,by+5.),side);
    c.line((54.,52.),(78.,52.),mix(clay,amber,heat*0.6));

    let ox=r.x+(r.width-w as u16)/2;
    let oy=r.y+(r.height-(h as u16).div_ceil(2))/2;
    for y in 0..h.div_ceil(2) {
        for x in 0..w {
            let top=c.pixels[(y*2)*w+x];
            let bottom=if y*2+1<h {c.pixels[(y*2+1)*w+x]} else {pal.ground};
            if let Some(cell)=buf.cell_mut((ox+x as u16,oy+y as u16)) {
                if top==bottom {cell.set_symbol(" ").set_bg(top).set_fg(top);}
                else {cell.set_symbol("▀").set_fg(top).set_bg(bottom);}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scene_moves_then_settles_without_touching_other_controls() {
        let pal=Pal::night();
        let bounds=Rect::new(0,0,100,40);
        let scene=Rect::new(3,2,80,28);
        let mut start=Buffer::empty(bounds);
        let mut end=start.clone();
        draw(&mut start,scene,0.,&pal); draw(&mut end,scene,1.8,&pal);
        assert_ne!(start,end);
        let mut later=Buffer::empty(bounds); draw(&mut later,scene,90.,&pal);
        assert_eq!(end,later);
        assert_eq!(end[(90,15)],Buffer::empty(bounds)[(90,15)]);
        for (w,h) in [(0,0),(8,4),(30,8),(80,24)] {
            draw(&mut Buffer::empty(bounds),Rect::new(0,0,w,h),0.7,&pal);
        }
    }
}
