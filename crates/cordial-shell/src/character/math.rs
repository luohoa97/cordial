//! Vectors and matrices, as far as the logo and the character need them.

pub type Vec3 = [f64; 3];
/// Rows of columns, applied to a column vector.
pub type Mat = [[f64; 4]; 4];

pub const UNMOVED: Mat = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

pub fn mul(a: &Mat, b: &Mat) -> Mat {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
}

pub fn product(all: &[Mat]) -> Mat {
    all.iter().fold(UNMOVED, |r, m| mul(&r, m))
}

pub fn at(m: &Mat, p: Vec3) -> Vec3 {
    std::array::from_fn(|i| (0..3).map(|k| m[i][k] * p[k]).sum::<f64>() + m[i][3])
}

pub fn shift([x, y, z]: Vec3) -> Mat {
    [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, y], [0.0, 0.0, 1.0, z], [0.0, 0.0, 0.0, 1.0]]
}

pub fn scaled(k: f64) -> Mat {
    [[k, 0.0, 0.0, 0.0], [0.0, k, 0.0, 0.0], [0.0, 0.0, k, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Degrees. Positive tips the top towards the viewer.
pub fn rx(a: f64) -> Mat {
    let (s, c) = a.to_radians().sin_cos();
    [[1.0, 0.0, 0.0, 0.0], [0.0, c, -s, 0.0], [0.0, s, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Degrees. Positive turns the face to the picture's right.
pub fn ry(a: f64) -> Mat {
    let (s, c) = a.to_radians().sin_cos();
    [[c, 0.0, s, 0.0], [0.0, 1.0, 0.0, 0.0], [-s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Degrees. Positive tips the top to the picture's left.
pub fn rz(a: f64) -> Mat {
    let (s, c) = a.to_radians().sin_cos();
    [[c, -s, 0.0, 0.0], [s, c, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Turn by `turn`, with the rest point `rest` landing on `on`.
pub fn pin(turn: &Mat, rest: Vec3, on: Vec3) -> Mat {
    product(&[shift(on), *turn, shift(rest.map(|c| -c))])
}

pub fn add(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] + b[i])
}

pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] - b[i])
}

pub fn add_scaled(a: Vec3, b: Vec3, k: f64) -> Vec3 {
    std::array::from_fn(|i| a[i] + b[i] * k)
}

pub fn dot(a: Vec3, b: Vec3) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

pub fn size(a: Vec3) -> f64 {
    dot(a, a).sqrt()
}

pub fn unit(a: Vec3) -> Vec3 {
    let n = size(a);
    a.map(|x| x / if n == 0.0 { 1.0 } else { n })
}

pub fn transposed(m: &Mat) -> Mat {
    std::array::from_fn(|i| std::array::from_fn(|j| m[j][i]))
}
