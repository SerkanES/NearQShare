fn main() {
    println!("cargo:rerun-if-changed=assets/nearqshare.ico");
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon("assets/nearqshare.ico")
        .set("ProductName", "NearQShare")
        .set("FileDescription", "NearQShare");
    resource.compile().expect("could not add the icon to the program");
}
