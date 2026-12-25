fn identity<T>(value:T)->T{return value;}
fn edit<@a,@b>(first:i32~a,second:i32~b){
 let pair=identity::<(i32~a,i32~b)>((first,second));
 var (left,right)=pair;
 left.*+=1;
 right.*+=2;
}
fn main()->i32{var first:i32=20;var second:i32=19;edit(first~,second~);return first+second-42;}
