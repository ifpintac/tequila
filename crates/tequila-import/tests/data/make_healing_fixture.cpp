// Writes healing.step, the fixture OpenCASCADE's healing is compared on
// (tests in src/occt.rs): curved faces with holes, points where a surface
// closes on itself, two solids in one part, a part placed twice, names,
// colours and layers - and, like Siemens NX's files, no word on where an edge
// runs across its face, so that the healing has every one to work out.
//
//   o=/opt/homebrew/opt/opencascade
//   c++ -std=c++17 -I$o/include/opencascade make_healing_fixture.cpp -L$o/lib \
//     -lTKernel -lTKMath -lTKG3d -lTKBRep -lTKTopAlgo -lTKPrim -lTKBO -lTKFillet \
//     -lTKDESTEP -lTKXSBase -lTKXCAF -lTKLCAF -lTKCDF -o make && ./make healing.step

#include <BRepAlgoAPI_Common.hxx>
#include <BRepAlgoAPI_Cut.hxx>
#include <BRepAlgoAPI_Fuse.hxx>
#include <BRepBuilderAPI_MakeEdge.hxx>
#include <BRepFilletAPI_MakeFillet.hxx>
#include <BRepPrimAPI_MakeBox.hxx>
#include <BRepPrimAPI_MakeCone.hxx>
#include <BRepPrimAPI_MakeCylinder.hxx>
#include <BRepPrimAPI_MakeSphere.hxx>
#include <BRep_Builder.hxx>
#include <BRep_Tool.hxx>
#include <Geom_CylindricalSurface.hxx>
#include <Interface_Static.hxx>
#include <Quantity_Color.hxx>
#include <STEPCAFControl_Controller.hxx>
#include <STEPCAFControl_Writer.hxx>
#include <TDataStd_Name.hxx>
#include <TDocStd_Document.hxx>
#include <TopExp_Explorer.hxx>
#include <TopoDS.hxx>
#include <TopoDS_Compound.hxx>
#include <XCAFApp_Application.hxx>
#include <XCAFDoc_ColorTool.hxx>
#include <XCAFDoc_DocumentTool.hxx>
#include <XCAFDoc_LayerTool.hxx>
#include <XCAFDoc_ShapeTool.hxx>
#include <gp_Ax2.hxx>

static TopLoc_Location at(double x, double y, double z)
{
  gp_Trsf move;
  move.SetTranslation(gp_Vec(x, y, z));
  return TopLoc_Location(move);
}

// What a cut leaves is a compound with the solid in it.
static TopoDS_Shape solid_of(const TopoDS_Shape& shape) { return TopExp_Explorer(shape, TopAbs_SOLID).Current(); }

// A cover whose front is a slice of a wide cylinder, with holes through it.
static TopoDS_Shape cover()
{
  const gp_Ax2 along(gp_Pnt(0, 0, -97), gp_Dir(0, 1, 0));
  TopoDS_Shape shape = BRepAlgoAPI_Common(BRepPrimAPI_MakeBox(gp_Pnt(-30, 0, -5), gp_Pnt(30, 40, 10)), BRepPrimAPI_MakeCylinder(along, 100, 40));
  for (int x = -1; x <= 1; ++x)
  {
    for (int y = 1; y <= 3; ++y)
    {
      shape = BRepAlgoAPI_Cut(shape, BRepPrimAPI_MakeCylinder(gp_Ax2(gp_Pnt(x * 15, y * 10, -20), gp::DZ()), 3, 60));
    }
  }
  return solid_of(shape);
}

// A turned knob: a rounded rim, a cone that comes to a point, a round dimple.
static TopoDS_Shape knob()
{
  TopoDS_Shape             body = BRepPrimAPI_MakeCylinder(10, 12);
  BRepFilletAPI_MakeFillet round(body);
  for (TopExp_Explorer e(body, TopAbs_EDGE); e.More(); e.Next())
  {
    TopLoc_Location location;
    double          first, last;
    const gp_Pnt    p = BRep_Tool::Curve(TopoDS::Edge(e.Current()), first, last)->Value(first);
    const gp_Pnt    q = BRep_Tool::Curve(TopoDS::Edge(e.Current()), first, last)->Value((first + last) / 2);
    if (p.Z() > 11.9 && q.Z() > 11.9)
    {
      round.Add(2, TopoDS::Edge(e.Current()));
      break;
    }
  }
  const TopoDS_Shape tip = BRepPrimAPI_MakeCone(gp_Ax2(gp_Pnt(0, 0, 0), gp_Dir(0, 0, -1)), 10, 0, 8);
  return solid_of(BRepAlgoAPI_Cut(BRepAlgoAPI_Fuse(round.Shape(), tip), BRepPrimAPI_MakeSphere(gp_Pnt(0, 0, 16), 6)));
}

int main(int argc, char** argv)
{
  if (argc < 2)
  {
    return 2;
  }
  Handle(TDocStd_Document) document;
  XCAFApp_Application::GetApplication()->NewDocument("MDTV-XCAF", document);
  XCAFDoc_DocumentTool::SetLengthUnit(document, 1.0, UnitsMethods_LengthUnit_Millimeter);
  const auto shapes  = XCAFDoc_DocumentTool::ShapeTool(document->Main());
  const auto colours = XCAFDoc_DocumentTool::ColorTool(document->Main());
  const auto layers  = XCAFDoc_DocumentTool::LayerTool(document->Main());

  const auto colour = [&](const TDF_Label& label, double r, double g, double b) { colours->SetColor(label, Quantity_Color(r, g, b, Quantity_TOC_sRGB), XCAFDoc_ColorSurf); };

  const TDF_Label front = shapes->AddShape(cover(), false);
  TDataStd_Name::Set(front, "Cover");
  colour(front, 0.1, 0.2, 0.6);
  layers->SetLayer(front, TCollection_ExtendedString("Outer"));
  // The curved front face in a colour of its own.
  for (TopExp_Explorer f(shapes->GetShape(front), TopAbs_FACE); f.More(); f.Next())
  {
    const auto round = Handle(Geom_CylindricalSurface)::DownCast(BRep_Tool::Surface(TopoDS::Face(f.Current())));
    if (!round.IsNull() && round->Radius() > 50)
    {
      colour(shapes->AddSubShape(front, f.Current()), 0.8, 0.1, 0.1);
    }
  }

  const TDF_Label turned = shapes->AddShape(knob(), false);
  TDataStd_Name::Set(turned, "Knob");
  layers->SetLayer(turned, TCollection_ExtendedString("Controls"));

  // One part of two solids, each with a name and a colour.
  BRep_Builder    builder;
  TopoDS_Compound pair;
  builder.MakeCompound(pair);
  const TopoDS_Shape left  = BRepPrimAPI_MakeSphere(gp_Pnt(-12, 0, 0), 6);
  const TopoDS_Shape right = solid_of(BRepAlgoAPI_Cut(BRepPrimAPI_MakeCylinder(gp_Ax2(gp_Pnt(12, 0, -6), gp::DZ()), 6, 12), BRepPrimAPI_MakeCylinder(gp_Ax2(gp_Pnt(12, -10, 0), gp::DY()), 3, 20)));
  builder.Add(pair, left);
  builder.Add(pair, right);
  const TDF_Label both = shapes->AddShape(pair, false);
  TDataStd_Name::Set(both, "Pair");
  const TDF_Label first = shapes->AddSubShape(both, left), second = shapes->AddSubShape(both, right);
  TDataStd_Name::Set(first, "Ball");
  TDataStd_Name::Set(second, "Socket");
  colour(first, 0.1, 0.6, 0.2);
  colour(second, 0.9, 0.7, 0.1);
  layers->SetLayer(second, TCollection_ExtendedString("Inserts"));

  const TDF_Label whole = shapes->NewShape();
  TDataStd_Name::Set(whole, "Healing fixture");
  shapes->AddComponent(whole, front, TopLoc_Location());
  shapes->AddComponent(whole, turned, at(-15, 60, 0));
  shapes->AddComponent(whole, turned, at(15, 60, 0));
  shapes->AddComponent(whole, both, at(0, 85, 0));
  shapes->UpdateAssemblies();

  STEPCAFControl_Controller::Init();
  Interface_Static::SetIVal("write.surfacecurve.mode", 0);
  Interface_Static::SetIVal("write.stepcaf.subshapes.name", 1);
  STEPCAFControl_Writer writer;
  writer.SetColorMode(true);
  writer.SetNameMode(true);
  writer.SetLayerMode(true);
  return writer.Transfer(document) && writer.Write(argv[1]) == IFSelect_RetDone ? 0 : 1;
}
