import api;
pub struct Maker{}
pub struct CountMaker{}
pub struct Parcel{items:Vec<i32>,}
impl api.Factory for Maker{type Item=Parcel;}
impl api.Factory for CountMaker{type Item=i32;}
pub fn parcel()->Parcel{
    let items:Vec<i32>=Vec.new();
    return Parcel{items:items};
}
pub fn length(value:Parcel^)->i64{return value.items.len();}
