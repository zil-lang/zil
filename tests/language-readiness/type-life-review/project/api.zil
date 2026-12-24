pub fn first<@a,T:Copy,@b>(value:T^a,other:T^b)->T^a{return value;}
pub fn selected_type<T:Copy>(value:T)->Type{return T;}
